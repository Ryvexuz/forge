//! Height fields: grids whose points can be changed while they are on the screen, and larger ones
//! that come in tiles.
use super::decoded::PictureFile;
use super::describe::is_finite;
use super::light::View;
use super::loading::{Changing, ModelLoader};
use super::model::Picture;
use super::pipelines::{
    Each, GroundPipelines, Later, Layouts, ModelPipelines, Sampling, Stage, Task, When, do_all,
};
use super::renderer::{bind, extent, guarded, texture};
use super::texture::half;
use super::wide::{
    LoadedTile, PackedWindows, TileLoader, TileTextures, Tiles, WIDE_TILE, WideGround, WideTile,
    levels_of,
};
use super::{Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use picture_blocks::Kind;
use std::ops::Range;
use std::sync::Arc;
use wgpu::util::DeviceExt;

/// Layers that one [`Ground`] can have.
pub const MAX_GROUND_LAYERS: usize = 8;

/// Cells along each side of the pieces that ground is drawn in.
const PIECE: u32 = 32;
/// A piece is cut in four when it is nearer than this many times its size. With less than 2.1 a
/// piece could touch one that is not half or twice its size.
const FINE: f32 = 2.5;

/// Ground on the graphics card. Stays valid until it is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroundId {
    slot: u32,
    turn: u32,
}

/// Heights on a rectangular grid, from 2 by 2 points up to the largest texture of the graphics
/// card, and what they are made of. Points go along +X within a row and along +Z from row to row.
///
/// Far parts are drawn with fewer triangles, so a large grid costs hardly more than a small one.
#[derive(Clone, Copy, Debug)]
pub struct Ground<'a> {
    /// Middle of the grid. Heights count from its Y.
    pub center: [f32; 3],
    /// Metres from the first to the last point along X and Z.
    pub size: [f32; 2],
    pub columns: u32,
    pub rows: u32,
    pub heights: &'a [f32],
    /// Up to [`MAX_GROUND_LAYERS`]. Without any the ground is plain grey.
    pub layers: &'a [GroundLayer<'a>],
    /// Without it the first layer covers everything.
    pub mix: Option<GroundMix<'a>>,
}

/// One material of the ground. Its pictures are laid on from above, and from the side where the
/// ground is steep. In the distance larger copies take over, so they do not show as a pattern.
#[derive(Clone, Copy, Debug)]
pub struct GroundLayer<'a> {
    /// sRGB, multiplied with `tint`.
    pub color: Option<&'a Arc<PictureFile>>,
    /// As in glTF, with green pointing up in the picture.
    pub normal: Option<&'a Arc<PictureFile>>,
    /// Metres that one copy of the pictures covers.
    pub tile: f32,
    pub tint: [f32; 3],
    pub roughness: f32,
    /// Strength of `normal`. One is the picture as it is.
    pub relief: f32,
    /// Occlusion in red, roughness in green and height in blue, in the place of `roughness`. Where
    /// layers mix, those that are higher there come first. As large as `color`.
    pub data: Option<&'a Arc<PictureFile>>,
    /// How the pictures are laid so that they never repeat. Without it they do.
    pub laying: Option<GroundLaying>,
}

/// Pictures laid as the node `surface` of a material does it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundLaying {
    /// Metres that the pictures cover from their bottom to their top. [`GroundLayer::tile`] is across.
    pub up: f32,
    /// Pieces in the pictures, across and up.
    pub cells: [f32; 2],
    /// As in [`materials::Laying::kind`].
    pub kind: u8,
    pub turned: bool,
    /// From 0 to 1 how much dirt lies in its hollows and in patches, for a layer that has heights.
    pub dirt: f32,
    pub dirt_color: [f32; 3],
    /// Metres between the lowest and the highest that `data` knows, for a layer that has heights. Nothing for one
    /// that is flat, but for its relief.
    pub depth: f32,
}

impl Default for GroundLayer<'_> {
    fn default() -> Self {
        Self {
            color: None,
            normal: None,
            tile: 4.0,
            tint: [1.0; 3],
            roughness: 0.9,
            relief: 1.0,
            data: None,
            laying: None,
        }
    }
}

/// How much of each layer there is at a grid of points that spans the ground like the heights do.
/// It can have a different number of points, and is blended between them.
#[derive(Clone, Copy, Debug)]
pub struct GroundMix<'a> {
    pub columns: u32,
    pub rows: u32,
    /// Row by row, and at each point one byte for every layer.
    pub shares: &'a [u8],
}

/// A rectangle of points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub column: u32,
    pub row: u32,
    pub columns: u32,
    pub rows: u32,
}

impl Region {
    fn check(&self, columns: u32, rows: u32) -> Result<(), String> {
        let fits = |from: u32, count: u32, all: u32| {
            count > 0 && from.checked_add(count).is_some_and(|end| end <= all)
        };
        if fits(self.column, self.columns, columns) && fits(self.row, self.rows, rows) {
            Ok(())
        } else {
            Err(format!("{self:?} is not within {columns} by {rows} points"))
        }
    }

    const fn points(&self) -> usize {
        self.columns as usize * self.rows as usize
    }

    /// Where it starts and ends, from 0 to 1 across a grid of so many points.
    fn shares(&self, columns: u32, rows: u32) -> [[f32; 2]; 2] {
        let share = |at: u32, count: u32| at as f32 / (count.max(2) - 1) as f32;
        let end = [self.column + self.columns - 1, self.row + self.rows - 1];
        [
            [share(self.column, columns), share(self.row, rows)],
            [share(end[0], columns), share(end[1], rows)],
        ]
    }

    /// One point more on each side that has one.
    fn grown(&self, columns: u32, rows: u32) -> Self {
        let column = self.column.saturating_sub(1);
        let row = self.row.saturating_sub(1);
        Self {
            column,
            row,
            columns: (self.column + self.columns + 1).min(columns) - column,
            rows: (self.row + self.rows + 1).min(rows) - row,
        }
    }
}

impl Ground<'_> {
    pub(super) fn check(&self, limit: u32) -> Result<(), String> {
        let Self { columns, rows, .. } = *self;
        let grid = |what: &str, columns: u32, rows: u32, least: u32, count: usize, each: usize| {
            if columns.min(rows) < least || columns.max(rows) > limit {
                return Err(format!("{what} of {columns} by {rows} points"));
            }
            let expected = columns as usize * rows as usize * each;
            if count == expected {
                Ok(())
            } else {
                Err(format!("{what} has {count} numbers instead of {expected}"))
            }
        };
        grid("ground", columns, rows, 2, self.heights.len(), 1)?;
        check_heights(self.heights)?;
        let sound = |v: f32| v.is_finite() && v > 0.0;
        if !is_finite(self.center) || !self.size.into_iter().all(sound) {
            return Err(format!("ground of {:?} m at {:?}", self.size, self.center));
        }
        check_layers(self.layers, limit)?;
        if let Some(mix) = &self.mix {
            if self.layers.is_empty() {
                return Err("ground has a mix of no layers".into());
            }
            let (count, each) = (mix.shares.len(), self.layers.len());
            grid(
                "mix of ground layers",
                mix.columns,
                mix.rows,
                1,
                count,
                each,
            )?;
        }
        Ok(())
    }
}

pub(super) fn check_layers(layers: &[GroundLayer], limit: u32) -> Result<(), String> {
    if layers.len() > MAX_GROUND_LAYERS {
        return Err(format!(
            "ground with {} layers, more than {MAX_GROUND_LAYERS}",
            layers.len()
        ));
    }
    for (i, layer) in layers.iter().enumerate() {
        if !(layer.tile.is_finite() && layer.tile > 0.0) {
            return Err(format!("ground layer {i} has a tile of {} m", layer.tile));
        }
        if let Some(laying) = &layer.laying {
            let [across, up] = laying.cells;
            if !(is_finite([laying.up, across, up]) && laying.up > 0.0 && across.min(up) >= 1.0) {
                return Err(format!("ground layer {i} is laid as {laying:?}"));
            }
        }
        for picture in [layer.color, layer.normal, layer.data]
            .into_iter()
            .flatten()
        {
            picture
                .check(limit)
                .map_err(|e| format!("ground layer {i}: {e}"))?;
        }
    }
    Ok(())
}

fn check_heights(heights: &[f32]) -> Result<(), String> {
    match heights.iter().find(|h| !h.is_finite() || h.abs() >= 1e6) {
        Some(h) => Err(format!("ground with a height of {h}")),
        None => Ok(()),
    }
}

/// From where the ground is seen, as far as it decides how fine it is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sight {
    /// X and Z.
    pub at: [f32; 2],
    /// Height above the ground, squared.
    pub above: f32,
    /// How much the distance along the ground counts.
    pub along: f32,
}

impl Sight {
    fn distance(&self, to: [f32; 2]) -> f32 {
        let d = [to[0] - self.at[0], to[1] - self.at[1]];
        ((d[0] * d[0] + d[1] * d[1]) * self.along + self.above).sqrt()
    }
}

/// A square of 32 by 32 cells, `step` points apart.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub(super) struct Piece {
    column: u32,
    row: u32,
    step: u32,
}

/// A piece in the world, with a sphere and half the size of a box around it.
pub(super) struct Placed {
    piece: Piece,
    pub center: Vec3,
    pub radius: f32,
    pub half: Vec3,
    /// Cells may be missing in it.
    holed: bool,
}

/// Lowest and highest point of every piece of one size.
struct Level {
    across: u32,
    down: u32,
    spans: Vec<[f32; 2]>,
}

/// Where a ground is, and how high its pieces reach.
struct Shape {
    columns: u32,
    rows: u32,
    center: Vec3,
    size: [f32; 2],
    /// From the finest to one piece that holds everything.
    levels: Vec<Level>,
}

impl Shape {
    fn new(center: Vec3, size: [f32; 2], [columns, rows]: [u32; 2]) -> Self {
        let mut levels = Vec::new();
        let mut side = PIECE;
        loop {
            let across = (columns - 1).div_ceil(side);
            let down = (rows - 1).div_ceil(side);
            levels.push(Level {
                across,
                down,
                spans: vec![[0.0; 2]; across as usize * down as usize],
            });
            if across * down == 1 {
                break;
            }
            side *= 2;
        }
        Self {
            columns,
            rows,
            center,
            size,
            levels,
        }
    }

    /// Finds the lowest and highest points again for the pieces that hold some of these, which
    /// belong to `level`.
    fn raise(&mut self, level: usize, mut columns: Range<u32>, mut rows: Range<u32>) {
        for i in level + 1..self.levels.len() {
            let (finer, coarser) = self.levels.split_at_mut(i);
            let (finer, level) = (&finer[i - 1], &mut coarser[0]);
            let up = |r: Range<u32>| r.start / 2..r.end.div_ceil(2);
            (columns, rows) = (up(columns), up(rows));
            for y in rows.clone() {
                for x in columns.clone() {
                    let mut span = [f32::INFINITY, f32::NEG_INFINITY];
                    for y in y * 2..(y * 2 + 2).min(finer.down) {
                        for x in x * 2..(x * 2 + 2).min(finer.across) {
                            let [lo, hi] = finer.spans[(y * finer.across + x) as usize];
                            span = [span[0].min(lo), span[1].max(hi)];
                        }
                    }
                    level.spans[(y * level.across + x) as usize] = span;
                }
            }
        }
    }

    /// Lowest and highest point of all.
    fn span(&self) -> [f32; 2] {
        self.levels[self.levels.len() - 1].spans[0].map(|h| h + self.center[1])
    }

    fn spacing(&self) -> [f32; 2] {
        [
            self.size[0] / (self.columns - 1) as f32,
            self.size[1] / (self.rows - 1) as f32,
        ]
    }

    /// Where points one cell apart end, and points two cells apart begin.
    fn reach(&self) -> f32 {
        let [x, z] = self.spacing();
        2.0 * FINE * PIECE as f32 * x.max(z)
    }

    /// Corners of a piece on the ground, and its lowest and highest point.
    fn bounds(&self, level: usize, x: u32, y: u32) -> ([[f32; 2]; 2], [f32; 2]) {
        let side = PIECE << level;
        let [dx, dz] = self.spacing();
        let place = |column: u32, row: u32| {
            [
                self.center[0] + column.min(self.columns - 1) as f32 * dx - 0.5 * self.size[0],
                self.center[2] + row.min(self.rows - 1) as f32 * dz - 0.5 * self.size[1],
            ]
        };
        let all = &self.levels[level];
        let span = all.spans[(y * all.across + x) as usize].map(|h| h + self.center[1]);
        let corners = [
            place(x * side, y * side),
            place((x + 1) * side, (y + 1) * side),
        ];
        (corners, span)
    }

    /// Fills in the lowest and highest points of tiles of [`WIDE_TILE`] cells.
    fn measure_tiles(&mut self, tiles: u32, spans: &[[f32; 2]]) {
        let first = &mut self.levels[0];
        let each = WIDE_TILE / PIECE;
        for (i, span) in (0..).zip(&mut first.spans) {
            let (x, y) = (i % first.across, i / first.across);
            *span = spans[(y / each * tiles + x / each) as usize];
        }
        let (across, down) = (first.across, first.down);
        self.raise(0, 0..across, 0..down);
    }

    /// The same with the 4 by 4 pieces of a tile that shows every `1 << level`th point.
    fn measure_tile(&mut self, tile: WideTile, spans: &[[f32; 2]; 16]) {
        let level = tile.level as usize;
        let Some(pieces) = self.levels.get_mut(level) else {
            return;
        };
        let each = WIDE_TILE / PIECE;
        let columns = tile.column * each..((tile.column + 1) * each).min(pieces.across);
        let rows = tile.row * each..((tile.row + 1) * each).min(pieces.down);
        for y in rows.clone() {
            for x in columns.clone() {
                let from = (y % each * each + x % each) as usize;
                pieces.spans[(y * pieces.across + x) as usize] = spans[from];
            }
        }
        self.raise(level, columns, rows);
    }

    /// The pieces to draw. Together they cover every cell once, and
    /// two that touch differ in size by a factor of two at most.
    fn pieces(&self, sight: &Sight) -> Vec<Placed> {
        let mut out = Vec::new();
        let mut open = vec![(self.levels.len() - 1, 0, 0)];
        let reach = self.reach();
        while let Some((level, x, y)) = open.pop() {
            let ([from, to], [lo, hi]) = self.bounds(level, x, y);
            let nearest = std::array::from_fn(|k| sight.at[k].clamp(from[k], to[k]));
            let step = 1 << level;
            if level > 0 && sight.distance(nearest) < 0.5 * reach * step as f32 {
                let finer = &self.levels[level - 1];
                for y in y * 2..(y * 2 + 2).min(finer.down) {
                    for x in x * 2..(x * 2 + 2).min(finer.across) {
                        open.push((level - 1, x, y));
                    }
                }
                continue;
            }
            let center = [
                0.5 * (from[0] + to[0]),
                0.5 * (lo + hi),
                0.5 * (from[1] + to[1]),
            ];
            let away = sub([to[0], hi, to[1]], center);
            let piece = Piece {
                column: x * step * PIECE,
                row: y * step * PIECE,
                step,
            };
            out.push(Placed {
                piece,
                center,
                radius: dot(away, away).sqrt(),
                half: away,
                holed: false,
            });
        }
        out
    }
}

/// The heights on this side, and what follows from them.
struct Field {
    shape: Shape,
    heights: Vec<f32>,
}

impl Field {
    fn new(ground: &Ground) -> Self {
        let mut field = Self {
            shape: Shape::new(ground.center, ground.size, [ground.columns, ground.rows]),
            heights: ground.heights.to_vec(),
        };
        field.measure(field.whole());
        field
    }

    const fn whole(&self) -> Region {
        Region {
            column: 0,
            row: 0,
            columns: self.shape.columns,
            rows: self.shape.rows,
        }
    }

    fn put(&mut self, region: Region, heights: &[f32]) {
        let rows = heights.chunks_exact(region.columns as usize);
        for (row, source) in (region.row..).zip(rows) {
            let from = (row * self.shape.columns + region.column) as usize;
            self.heights[from..from + source.len()].copy_from_slice(source);
        }
        self.measure(region);
    }

    /// Finds the lowest and highest points again for pieces that hold a point of the region.
    fn measure(&mut self, region: Region) {
        // A point on a border belongs to the pieces on both sides.
        let touched = |from: u32, count: u32, all: u32| {
            from.saturating_sub(1) / PIECE..((from + count - 1) / PIECE).min(all - 1) + 1
        };
        let first = &mut self.shape.levels[0];
        let columns = touched(region.column, region.columns, first.across);
        let rows = touched(region.row, region.rows, first.down);
        for y in rows.clone() {
            for x in columns.clone() {
                let right = ((x + 1) * PIECE + 1).min(self.shape.columns);
                let bottom = ((y + 1) * PIECE + 1).min(self.shape.rows);
                let mut span = [f32::INFINITY, f32::NEG_INFINITY];
                for row in y * PIECE..bottom {
                    let at = |column: u32| (row * self.shape.columns + column) as usize;
                    for &h in &self.heights[at(x * PIECE)..at(right)] {
                        span = [span[0].min(h), span[1].max(h)];
                    }
                }
                first.spans[(y * first.across + x) as usize] = span;
            }
        }
        self.shape.raise(0, columns, rows);
    }

    /// Metres of height per metre along X and Z, for each point of a region.
    fn slopes(&self, region: Region) -> Vec<[u16; 2]> {
        let [dx, dz] = self.shape.spacing();
        let at = |column: u32, row: u32| self.heights[(row * self.shape.columns + column) as usize];
        let mut out = Vec::with_capacity(region.points());
        for row in region.row..region.row + region.rows {
            let (above, below) = (row.saturating_sub(1), (row + 1).min(self.shape.rows - 1));
            for column in region.column..region.column + region.columns {
                let left = column.saturating_sub(1);
                let right = (column + 1).min(self.shape.columns - 1);
                out.push([
                    half((at(right, row) - at(left, row)) / ((right - left) as f32 * dx)),
                    half((at(column, below) - at(column, above)) / ((below - above) as f32 * dz)),
                ]);
            }
        }
        out
    }
}

/// A layer as land.wgsl has it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PackedLayer {
    tint: [f32; 4],
    traits: [f32; 4],
    laid: [f32; 4],
    more: [f32; 4],
    dirt: [f32; 4],
}

/// The pictures of a layer as the shader reads them: height in the fourth channel of the colour, and
/// occlusion and roughness in the last two of the relief, whose third one can be worked out.
fn packed(layer: &GroundLayer) -> Result<[Option<Arc<PictureFile>>; 2], String> {
    let Some(data) = layer.data else {
        return Ok([layer.color, layer.normal].map(Option::<&_>::cloned));
    };
    let with = |picture: Option<&Arc<PictureFile>>, plain: [u8; 4], channels: Channels| {
        let sum = |of: &Arc<PictureFile>| of.sum(Kind::Numbers, u32::MAX);
        let sums = (picture.map(sum).transpose()?, sum(data)?);
        // A name for all that it is made of. Another number if it is made in another way.
        let name = format!("a layer of ground 1 {sums:?} {plain:?} {channels:?}");
        let size = picture.map_or(data.size(), |picture| picture.size());
        let (picture, data) = (picture.cloned(), data.clone());
        let draw = move || {
            let picture = picture.as_ref().map(|picture| picture.pixels());
            Ok(joined(
                picture.transpose()?,
                data.pixels()?,
                plain,
                channels,
            ))
        };
        Ok::<_, String>(Some(Arc::new(PictureFile::drawn(
            name.as_bytes(),
            size,
            draw,
        ))))
    };
    Ok([
        with(layer.color, [255; 4], &[(3, 2)])?,
        with(layer.normal, [128, 128, 255, 255], &[(2, 0), (3, 1)])?,
    ])
}

/// To which channels of a picture those of another one go.
type Channels = &'static [(usize, usize)];

/// A picture, or a plain one, with some channels of another.
fn joined(
    picture: Option<&Picture>,
    data: &Picture,
    plain: [u8; 4],
    channels: Channels,
) -> Picture {
    let (width, height) = picture.map_or((data.width, data.height), |p| (p.width, p.height));
    let mut rgba = match picture {
        Some(picture) => picture.rgba.clone(),
        None => plain.repeat(width as usize * height as usize),
    };
    for (i, texel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let at = (y * data.height / height) * data.width + x * data.width / width;
        for (to, from) in channels {
            texel[*to] = data.rgba[at as usize * 4 + from];
        }
    }
    Picture {
        width,
        height,
        rgba,
    }
}

/// `Land` in land.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Land {
    center: [f32; 4],
    size: [f32; 4],
    sight: [f32; 4],
    reach: [f32; 4],
    layers: [PackedLayer; MAX_GROUND_LAYERS],
}

/// Bytes before `sight` in [`Land`].
const SIGHT: u64 = std::mem::offset_of!(Land, sight) as u64;

/// One ground on the graphics card.
struct Shelved {
    body: Body,
    sight: Option<[f32; 4]>,
    /// [`Land`], and [`PackedWindows`] after it for one that comes in tiles.
    data: wgpu::Buffer,
    shape: wgpu::BindGroup,
    whole: wgpu::BindGroup,
    skin: Skin,
    /// Different after every change.
    revision: u64,
}

enum Body {
    Grid(Box<Grid>),
    Wide(Box<Wide>),
}

/// Cells along the sides of a part of the ground as bounced light meets it, and how many cells it has
/// on the whole. Where it would have more, one stands for several.
const TRACED: (u32, u32) = (32, 1 << 16);

/// What the ground is made of on the whole.
struct Tones {
    /// The colour of each layer.
    layers: Vec<Vec3>,
    /// Columns, rows and colours of the mix, or one colour for everything.
    size: [u32; 2],
    colors: Vec<Vec3>,
}

impl Tones {
    fn new(layers: Vec<Vec3>, mix: Option<&GroundMix>) -> Self {
        let first = layers.first().copied().unwrap_or([0.5; 3]);
        let size = mix.map_or([1, 1], |mix| [mix.columns, mix.rows]);
        let mut out = Self {
            layers,
            size,
            colors: vec![first; size[0] as usize * size[1] as usize],
        };
        if let Some(mix) = mix {
            let region = Region {
                column: 0,
                row: 0,
                columns: mix.columns,
                rows: mix.rows,
            };
            out.put(region, mix.shares);
        }
        out
    }

    fn put(&mut self, region: Region, shares: &[u8]) {
        let count = self.layers.len().max(1);
        let rows = shares.chunks_exact(region.columns as usize * count);
        for (row, shares) in (region.row..).zip(rows) {
            let from = (row * self.size[0] + region.column) as usize;
            for (color, shares) in self.colors[from..]
                .iter_mut()
                .zip(shares.chunks_exact(count))
            {
                let all: f32 = shares.iter().map(|s| f32::from(*s)).sum::<f32>().max(1.0);
                *color = [0.0; 3];
                for (share, layer) in shares.iter().zip(&self.layers) {
                    for (sum, tone) in color.iter_mut().zip(layer) {
                        *sum += tone * f32::from(*share) / all;
                    }
                }
            }
        }
    }

    /// At a place from 0 to 1 across the ground and down it.
    fn at(&self, place: [f32; 2]) -> Vec3 {
        let [x, y] = std::array::from_fn(|k| {
            let last = self.size[k] - 1;
            ((place[k] * last as f32).round().max(0.0) as u32).min(last)
        });
        self.colors[(y * self.size[0] + x) as usize]
    }
}

/// Ground whose points are all on the card.
struct Grid {
    field: Field,
    tones: Tones,
    /// What bounced light meets of it, part by part. `None` where that is not known any more.
    traced: Vec<Option<Arc<super::bounce::Shape>>>,
    /// Columns, rows and layers of the mix.
    mix: Option<(u32, u32, usize)>,
    heights: wgpu::Texture,
    slopes: wgpu::Texture,
    shares: [wgpu::Texture; 2],
    /// Textures whose smaller levels are out of date.
    stale: Vec<wgpu::Texture>,
}

impl Grid {
    /// How many of its cells stand together, and how many parts there are.
    fn traced_size(shape: &Shape) -> (u32, [u32; 2]) {
        let mut step = 1;
        let cells = |step: u32| [shape.columns, shape.rows].map(|n| (n - 1).div_ceil(step));
        while cells(step)[0] * cells(step)[1] > TRACED.1 {
            step *= 2;
        }
        (step, cells(step).map(|n| n.div_ceil(TRACED.0)))
    }

    /// Forgets the parts that hold cells between these shares of the ground.
    fn untrace(&mut self, low: [f32; 2], high: [f32; 2]) {
        let (step, [across, down]) = Self::traced_size(&self.field.shape);
        let cells = [self.field.shape.columns - 1, self.field.shape.rows - 1];
        let part = |place: f32, k: usize, off: f32, count: u32| {
            let cell = place * cells[k] as f32 + off;
            ((cell.max(0.0) as u32) / (step * TRACED.0)).min(count - 1)
        };
        for y in part(low[1], 1, -1.0, down)..=part(high[1], 1, 1.0, down) {
            for x in part(low[0], 0, -1.0, across)..=part(high[0], 0, 1.0, across) {
                self.traced[(y * across + x) as usize] = None;
            }
        }
    }

    fn trace(&mut self, budget: &mut usize) {
        let (step, [across, _]) = Self::traced_size(&self.field.shape);
        let Self {
            field,
            tones,
            traced,
            ..
        } = self;
        let Field { shape, heights } = field;
        let [dx, dz] = shape.spacing();
        let last = [shape.columns - 1, shape.rows - 1];
        let start = [0, 2].map(|k| shape.center[k]);
        let start = [
            start[0] - 0.5 * shape.size[0],
            start[1] - 0.5 * shape.size[1],
        ];
        for (i, part) in (0..).zip(traced).filter(|(_, part)| part.is_none()) {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let cells = [i % across, i / across].map(|n| n * TRACED.0);
            let cells: [Range<u32>; 2] = std::array::from_fn(|k| {
                cells[k]..(cells[k] + TRACED.0).min(last[k].div_ceil(step))
            });
            let corner = |x: u32, y: u32| {
                let [x, y] = [(x * step).min(last[0]), (y * step).min(last[1])];
                let height = heights[(y * shape.columns + x) as usize];
                [
                    start[0] + x as f32 * dx,
                    shape.center[1] + height,
                    start[1] + y as f32 * dz,
                ]
            };
            let color = |at: Vec3| {
                tones.at([
                    (at[0] - start[0]) / shape.size[0],
                    (at[2] - start[1]) / shape.size[1],
                ])
            };
            *part = super::bounce::Shape::of_cells(cells, corner, color).map(Arc::new);
        }
    }
}

/// Ground that comes in tiles.
struct Wide {
    shape: Shape,
    tiles: Tiles,
    textures: TileTextures,
    count: u32,
    layers: usize,
}

impl Shelved {
    fn shape(&self) -> &Shape {
        match &self.body {
            Body::Grid(grid) => &grid.field.shape,
            Body::Wide(wide) => &wide.shape,
        }
    }
}

struct Slot {
    turn: u32,
    ground: Option<Shelved>,
}

/// Layers with their pictures on the card.
struct Cover {
    count: usize,
    layers: [PackedLayer; MAX_GROUND_LAYERS],
    /// The colours of each, and then the reliefs.
    pictures: Vec<Changing>,
    /// The colour of each on the whole.
    tones: Vec<Vec3>,
}

/// All that one ground shows.
struct Skin {
    /// Heights, slopes and the mix.
    points: [wgpu::TextureView; 4],
    pictures: Vec<Changing>,
    /// How often they had changed when they were bound.
    changes: u32,
}

impl Skin {
    fn new(cover: Cover, points: [wgpu::TextureView; 4]) -> Self {
        Self {
            points,
            pictures: cover.pictures,
            changes: 0,
        }
    }

    fn changes(&self) -> u32 {
        self.pictures.iter().map(Changing::changes).sum()
    }

    fn bind(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        data: &wgpu::Buffer,
        white: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        // First, so that one that changes meanwhile is bound once more rather than never.
        self.changes = self.changes();
        let pictures = self.pictures.iter();
        let pictures = pictures.map(|picture| picture.view().unwrap_or_else(|| white.clone()));
        let pictures: Vec<_> = pictures.collect();
        let mut all = vec![data.as_entire_binding()];
        let views = self.points.iter().chain(&pictures);
        all.extend(views.map(wgpu::BindingResource::TextureView));
        bind(device, "ground", layout, &all)
    }
}

impl Cover {
    fn land(&self, shape: &Shape, mixed: bool, [last, tiles]: [f32; 2]) -> Land {
        let ([x, y, z], [wide, deep]) = (shape.center, shape.size);
        let ends = [shape.columns - 1, shape.rows - 1].map(|n| n as f32);
        Land {
            center: [x, y, z, self.count as f32],
            size: [wide, deep, ends[0], ends[1]],
            sight: [0.0; 4],
            reach: [shape.reach(), f32::from(u8::from(mixed)), last, tiles],
            layers: self.layers,
        }
    }
}

/// One ground in one frame.
pub(super) struct Spread {
    id: GroundId,
    wide: bool,
    pub pieces: Vec<Placed>,
}

/// Pieces of one ground that a pass draws.
pub(super) struct GroundBatch {
    id: GroundId,
    wide: bool,
    /// Cells may be missing in these.
    holed: bool,
    pieces: Range<u32>,
}

/// All ground on the graphics card.
#[derive(Default)]
pub(super) struct Grounds {
    slots: Vec<Slot>,
    changes: u64,
    /// Made with the first ground.
    tools: Option<Tools>,
    /// Made with the first of their kind.
    grid: Each<GroundPipelines>,
    wide: Each<GroundPipelines>,
}

struct Tools {
    indices: wgpu::Buffer,
    white: wgpu::TextureView,
}

/// The cells of one piece. They are cut between their second and their third corner, as physics and
/// the level editor have them.
fn piece_indices() -> Vec<u16> {
    let side = PIECE as u16 + 1;
    let cells = (0..PIECE as u16).flat_map(|y| (0..PIECE as u16).map(move |x| y * side + x));
    cells
        .flat_map(|a| {
            let (b, c) = (a + 1, a + side);
            [a, c, b, b, c, c + 1]
        })
        .collect()
}

const PIECE_INDICES: u32 = PIECE * PIECE * 6;

impl Grounds {
    /// Makes what draws grounds with only what a picture needs, as far as it is missing.
    pub(super) fn jobs(&self, without: u32, wire: bool) -> impl Iterator<Item = (When, Task)> {
        let kinds = [self.grid.get(), self.wide.get()].into_iter().flatten();
        kinds.flat_map(move |kind| {
            let lines = kind.wire.as_ref().filter(|_| wire).and_then(Later::job);
            let scene = (!wire).then(|| kind.scene.jobs(without));
            scene.into_iter().flatten().chain(lines)
        })
    }

    /// Has what draws grounds made for pictures with so many samples.
    pub(super) fn set_sampling(
        &mut self,
        device: &wgpu::Device,
        layouts: &Layouts,
        pictures: &ModelPipelines,
        sampling: Sampling,
    ) {
        for (each, wide) in [(&mut self.grid, false), (&mut self.wide, true)] {
            each.set(sampling);
            if each.is_used() {
                each.need(|s| GroundPipelines::new(device, layouts, pictures.light(), (wide, s)));
            }
        }
    }

    /// Makes what pictures with the other `sampling` need, for grounds of the kinds that there are.
    pub(super) fn others(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        pictures: &ModelPipelines,
        sampling: Sampling,
    ) -> impl Iterator<Item = Task> {
        let kinds = [(&self.grid, false), (&self.wide, true)].into_iter();
        let (light, without) = (pictures.light(), pictures.without());
        kinds
            .filter(|(each, _)| each.is_used())
            .filter_map(move |(each, wide)| {
                let (device, layouts) = (device.clone(), layouts.clone());
                each.job(sampling, move |sampling| {
                    let made = GroundPipelines::new(&device, &layouts, light, (wide, sampling));
                    do_all(made.scene.jobs(without));
                    made
                })
            })
    }

    fn get(&self, id: GroundId) -> Option<&Shelved> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.ground.as_ref().filter(|_| slot.turn == id.turn)
    }

    fn get_mut(&mut self, id: GroundId) -> Result<&mut Shelved, String> {
        let slot = self.slots.get_mut(id.slot as usize);
        let slot = slot.filter(|slot| slot.turn == id.turn);
        slot.and_then(|slot| slot.ground.as_mut())
            .ok_or_else(|| format!("{id:?} has been removed"))
    }

    pub(super) fn check(&self, id: GroundId) -> Result<(), String> {
        match self.get(id) {
            Some(_) => Ok(()),
            None => Err(format!("{id:?} has been removed")),
        }
    }

    pub(super) fn add(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        loader: &ModelLoader,
        ground: &Ground,
    ) -> Result<GroundId, String> {
        let shelved = self.shelve(ctx, layouts, loader, ground)?;
        Ok(self.store(shelved))
    }

    fn store(&mut self, shelved: Shelved) -> GroundId {
        let free = self.slots.iter().position(|s| s.ground.is_none());
        let slot = free.unwrap_or_else(|| {
            self.slots.push(Slot {
                turn: 0,
                ground: None,
            });
            self.slots.len() - 1
        });
        self.slots[slot].ground = Some(shelved);
        GroundId {
            slot: slot as u32,
            turn: self.slots[slot].turn,
        }
    }

    /// The caller has checked that there is one.
    pub(super) fn replace(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        loader: &ModelLoader,
        id: GroundId,
        ground: &Ground,
    ) -> Result<(), String> {
        let shelved = self.shelve(ctx, layouts, loader, ground)?;
        self.slots[id.slot as usize].ground = Some(shelved);
        Ok(())
    }

    pub(super) fn remove(&mut self, id: GroundId) {
        if self.get(id).is_some() {
            let slot = &mut self.slots[id.slot as usize];
            slot.ground = None;
            slot.turn += 1;
        }
    }

    pub(super) fn add_wide(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        loader: &ModelLoader,
        ground: &WideGround,
    ) -> Result<GroundId, String> {
        let device = &ctx.device;
        self.wide
            .need(|s| GroundPipelines::new(device, layouts, loader.pipelines().light(), (true, s)));
        let cells = ground.tiles * WIDE_TILE;
        let mut shape = Shape::new(ground.center, ground.size, [cells + 1; 2]);
        shape.measure_tiles(ground.tiles, ground.spans);
        let last = (levels_of(ground.tiles) - 1) as f32;
        let traits = [last, ground.tiles as f32];
        let cover = self.cover(ctx, loader, ground.layers)?;
        let mixed = ground.layers.len() > 1;
        let land = cover.land(&shape, mixed, traits);
        let tiles = Tiles::new(ground);
        let data = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wide ground"),
            contents: &[bytes_of(&land), bytes_of(&tiles.packed())].concat(),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let textures = TileTextures::new(device, ground);
        self.changes += 1;
        let mut skin = Skin::new(cover, textures.views());
        let shelved = Shelved {
            shape: textures.shape(device, layouts, &data),
            whole: skin.bind(device, &layouts.wide, &data, loader.white()),
            skin,
            body: Body::Wide(Box::new(Wide {
                shape,
                tiles,
                textures,
                count: ground.tiles,
                layers: ground.layers.len(),
            })),
            sight: None,
            data,
            revision: self.changes,
        };
        Ok(self.store(shelved))
    }

    fn wide_mut(&mut self, id: GroundId) -> Result<&mut Wide, String> {
        match &mut self.get_mut(id)?.body {
            Body::Wide(wide) => Ok(wide),
            Body::Grid(_) => Err(format!("{id:?} does not come in tiles")),
        }
    }

    pub(super) fn loader(&self, ctx: &Arc<GpuContext>, id: GroundId) -> Result<TileLoader, String> {
        self.check(id)?;
        let Some(Body::Wide(wide)) = self.get(id).map(|ground| &ground.body) else {
            return Err(format!("{id:?} does not come in tiles"));
        };
        Ok(TileLoader {
            ctx: ctx.clone(),
            ground: id,
            textures: wide.textures.clone(),
            tiles: wide.count,
            layers: wide.layers,
            spacing: wide.shape.spacing(),
        })
    }

    pub(super) fn wanted(&mut self, id: GroundId, eye: [f32; 2]) -> Result<Vec<WideTile>, String> {
        Ok(self.wide_mut(id)?.tiles.follow(eye))
    }

    pub(super) fn has(&self, id: GroundId, tile: WideTile) -> bool {
        self.get(id).is_some_and(|ground| match &ground.body {
            Body::Grid(_) => false,
            Body::Wide(wide) => wide.tiles.has(tile),
        })
    }

    /// Whether the card has every tile of the coarsest level, without which nothing is drawn.
    pub(super) fn is_whole(&self, id: GroundId) -> bool {
        self.get(id).is_some_and(|ground| match &ground.body {
            Body::Grid(_) => true,
            Body::Wide(wide) => wide.tiles.is_whole(),
        })
    }

    /// Whether the tile had a place.
    pub(super) fn take(&mut self, ctx: &GpuContext, loaded: LoadedTile) -> Result<bool, String> {
        let change = self.changes + 1;
        let id = loaded.ground;
        let wide = self.wide_mut(id)?;
        if !wide.tiles.takes(loaded.tile) {
            return Ok(false);
        }
        crate::submit(&ctx.queue, [loaded.commands]);
        wide.tiles.put(loaded.tile, loaded.holed);
        wide.shape.measure_tile(loaded.tile, &loaded.spans);
        self.get_mut(id)?.revision = change;
        self.changes = change;
        Ok(true)
    }

    pub(super) fn set_heights(
        &mut self,
        ctx: &GpuContext,
        id: GroundId,
        region: Region,
        heights: &[f32],
    ) -> Result<(), String> {
        let change = self.changes + 1;
        let shelved = self.get_mut(id)?;
        let Body::Grid(ground) = &mut shelved.body else {
            return Err(format!("{id:?} comes in tiles"));
        };
        let (columns, rows) = (ground.field.shape.columns, ground.field.shape.rows);
        region.check(columns, rows)?;
        if heights.len() != region.points() {
            return Err(format!("{} heights for {region:?}", heights.len()));
        }
        check_heights(heights)?;
        ground.field.put(region, heights);
        let [low, high] = region.shares(columns, rows);
        ground.untrace(low, high);
        write(&ctx.queue, &ground.heights, region, cast_slice(heights));
        let around = region.grown(columns, rows);
        let slopes = ground.field.slopes(around);
        write(&ctx.queue, &ground.slopes, around, cast_slice(&slopes));
        if !ground.stale.contains(&ground.slopes) {
            ground.stale.push(ground.slopes.clone());
        }
        shelved.revision = change;
        self.changes = change;
        Ok(())
    }

    pub(super) fn set_mix(
        &mut self,
        ctx: &GpuContext,
        id: GroundId,
        region: Region,
        shares: &[u8],
    ) -> Result<(), String> {
        let Body::Grid(ground) = &mut self.get_mut(id)?.body else {
            return Err(format!("{id:?} comes in tiles"));
        };
        let (columns, rows, layers) = ground.mix.ok_or("this ground has no mix to change")?;
        region.check(columns, rows)?;
        if shares.len() != region.points() * layers {
            return Err(format!(
                "{} shares for {region:?} of {layers} layers",
                shares.len()
            ));
        }
        ground.tones.put(region, shares);
        let [low, high] = region.shares(columns, rows);
        ground.untrace(low, high);
        for (texture, bytes) in ground.shares.iter().zip(split_shares(shares, layers)) {
            if texture.width() == columns && texture.height() == rows {
                write(&ctx.queue, texture, region, &bytes);
                if !ground.stale.contains(texture) {
                    ground.stale.push(texture.clone());
                }
            }
        }
        Ok(())
    }

    fn shelve(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        loader: &ModelLoader,
        ground: &Ground,
    ) -> Result<Shelved, String> {
        let device = &ctx.device;
        self.grid.need(|s| {
            GroundPipelines::new(device, layouts, loader.pipelines().light(), (false, s))
        });
        let cover = self.cover(ctx, loader, ground.layers)?;
        self.changes += 1;

        let field = Field::new(ground);
        use wgpu::TextureFormat as Format;
        use wgpu::TextureUsages as Usage;
        let make = |label, format, columns: u32, rows: u32, shrinks: bool| {
            let levels = if shrinks {
                columns.max(rows).ilog2() + 1
            } else {
                1
            };
            let usage = Usage::TEXTURE_BINDING | Usage::COPY_DST;
            device.create_texture(&wgpu::TextureDescriptor {
                usage: if shrinks {
                    usage | Usage::RENDER_ATTACHMENT
                } else {
                    usage
                },
                ..texture(label, extent(columns, rows, 1), format, levels)
            })
        };
        let (columns, rows) = (field.shape.columns, field.shape.rows);
        let heights = make("ground heights", Format::R32Float, columns, rows, false);
        write(
            &ctx.queue,
            &heights,
            field.whole(),
            cast_slice(&field.heights),
        );
        let slopes = make("ground slopes", Format::Rg16Float, columns, rows, true);
        write(
            &ctx.queue,
            &slopes,
            field.whole(),
            cast_slice(&field.slopes(field.whole())),
        );
        let mut stale = vec![slopes.clone()];

        let count = ground.layers.len();
        let shares = ["ground mix", "more ground mix"].map(|label| (label, label == "ground mix"));
        let shares = shares.map(|(label, first)| {
            let (columns, rows) = match &ground.mix {
                Some(mix) if first || count > 4 => (mix.columns, mix.rows),
                _ => (1, 1),
            };
            make(label, Format::Rgba8Unorm, columns, rows, true)
        });
        if let Some(mix) = &ground.mix {
            let region = Region {
                column: 0,
                row: 0,
                columns: mix.columns,
                rows: mix.rows,
            };
            let used = 1 + usize::from(count > 4);
            for (texture, bytes) in shares
                .iter()
                .zip(split_shares(mix.shares, count))
                .take(used)
            {
                write(&ctx.queue, texture, region, &bytes);
                stale.push(texture.clone());
            }
        }

        let land = cover.land(&field.shape, ground.mix.is_some(), [0.0; 2]);
        let data = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ground"),
            contents: bytes_of(&land),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let views = [&heights, &slopes, &shares[0], &shares[1]].map(view);
        let shape = [
            data.as_entire_binding(),
            wgpu::BindingResource::TextureView(&views[0]),
        ];
        let shape = bind(device, "ground shape", &layouts.land_shape, &shape);
        let tones = cover.tones.clone();
        let mut skin = Skin::new(cover, views);
        Ok(Shelved {
            shape,
            whole: skin.bind(device, &layouts.land, &data, loader.white()),
            skin,
            body: Body::Grid(Box::new(Grid {
                mix: ground.mix.map(|m| (m.columns, m.rows, count)),
                tones: Tones::new(tones, ground.mix.as_ref()),
                traced: {
                    let (_, [across, down]) = Grid::traced_size(&field.shape);
                    vec![None; (across * down) as usize]
                },
                field,
                heights,
                slopes,
                shares,
                stale,
            })),
            sight: None,
            data,
            revision: self.changes,
        })
    }

    /// Uploads the pictures of layers.
    fn cover(
        &mut self,
        ctx: &GpuContext,
        loader: &ModelLoader,
        layers: &[GroundLayer],
    ) -> Result<Cover, String> {
        let device = &ctx.device;
        self.tools.get_or_insert_with(|| Tools {
            indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("ground indices"),
                contents: cast_slice(&piece_indices()),
                usage: wgpu::BufferUsages::INDEX,
            }),
            white: loader.white().clone(),
        });
        let plain = [GroundLayer {
            tint: [0.5; 3],
            ..GroundLayer::default()
        }];
        let layers = if layers.is_empty() {
            &plain[..]
        } else {
            layers
        };
        let packed: Vec<_> = layers.iter().map(packed).collect::<Result<_, _>>()?;
        let picture = |i: usize| {
            let (which, kind) = match i.checked_sub(MAX_GROUND_LAYERS) {
                None => (0, Kind::Color),
                // How long the normals are where they are mixed says how rough the ground is from
                // afar, so all numbers count.
                Some(_) => (1, Kind::Numbers),
            };
            let layer = packed.get(i % MAX_GROUND_LAYERS)?;
            Some((layer[which].as_ref()?, kind))
        };
        let shown = threads::each(2 * MAX_GROUND_LAYERS, |i| {
            let Some((picture, kind)) = picture(i) else {
                return Ok(Changing::of(loader.white().clone()));
            };
            let made = guarded(ctx, || loader.file_now(picture, kind));
            let made = made.map_err(|e| e.to_string()).flatten();
            made.map_err(|e| format!("ground layer {}: {e}", i % MAX_GROUND_LAYERS))
        });
        let tone = |(layer, [color, _]): (&GroundLayer, &[Option<Arc<PictureFile>>; 2])| {
            let few = color.as_ref().map(|color| color.few(Kind::Color));
            let color = few.transpose()?.map_or([1.0; 3], super::bounce::mean);
            Ok::<_, String>(std::array::from_fn(|k| color[k] * layer.tint[k]))
        };
        let layer = |i: usize| layers.get(i);
        Ok(Cover {
            tones: layers
                .iter()
                .zip(&packed)
                .map(tone)
                .collect::<Result<_, _>>()?,
            count: layers.len(),
            layers: std::array::from_fn(|i| {
                layer(i).map_or_else(Zeroable::zeroed, |l| PackedLayer {
                    tint: [l.tint[0], l.tint[1], l.tint[2], 1.0 / l.tile],
                    traits: [
                        l.roughness,
                        l.relief,
                        f32::from(u8::from(l.color.or(l.data).is_some())),
                        f32::from(u8::from(l.normal.or(l.data).is_some())),
                    ],
                    laid: l.laying.map_or([0.0; 4], |laying| {
                        let [across, up] = laying.cells;
                        [
                            across,
                            up,
                            f32::from(laying.kind),
                            f32::from(u8::from(laying.turned)),
                        ]
                    }),
                    more: [
                        1.0 / l.laying.map_or(l.tile, |laying| laying.up),
                        f32::from(u8::from(l.laying.is_some())),
                        f32::from(u8::from(l.data.is_some())),
                        l.data.and(l.laying).map_or(0.0, |laying| laying.depth),
                    ],
                    dirt: l.laying.map_or([0.0; 4], |laying| {
                        let [r, g, b] = laying.dirt_color;
                        [r, g, b, laying.dirt]
                    }),
                })
            }),
            pictures: shown.into_iter().collect::<Result<_, _>>()?,
        })
    }

    /// Binds the pictures of layers anew where one has been compressed since.
    pub(super) fn renew(&mut self, device: &wgpu::Device, layouts: &Layouts) {
        let Some(tools) = &self.tools else { return };
        for ground in self
            .slots
            .iter_mut()
            .filter_map(|slot| slot.ground.as_mut())
        {
            if ground.skin.changes() != ground.skin.changes {
                let layout = match ground.body {
                    Body::Grid(_) => &layouts.land,
                    Body::Wide(_) => &layouts.wide,
                };
                ground.whole = ground.skin.bind(device, layout, &ground.data, &tools.white);
            }
        }
    }

    /// Finds out what bounced light meets of these, a few parts at a time after changes.
    pub(super) fn trace(&mut self, ids: &[GroundId]) {
        let mut budget = 4;
        for id in ids {
            if let Ok(ground) = self.get_mut(*id)
                && let Body::Grid(grid) = &mut ground.body
            {
                let mut all = usize::MAX;
                let is_new = grid.traced.iter().all(Option::is_none);
                grid.trace(if is_new { &mut all } else { &mut budget });
            }
        }
    }

    pub(super) fn traced(
        &self,
        ids: &[GroundId],
    ) -> impl Iterator<Item = &Arc<super::bounce::Shape>> {
        let bodies = ids.iter().filter_map(|id| Some(&self.get(*id)?.body));
        bodies.flat_map(|body| match body {
            Body::Grid(grid) => grid.traced.iter().flatten(),
            Body::Wide(_) => [].iter().flatten(),
        })
    }

    /// Changes whenever the shadow of any of these does.
    pub(super) fn revisions(&self, ids: &[GroundId]) -> Vec<(GroundId, u64)> {
        let shown = ids.iter().filter_map(|&id| Some((id, self.get(id)?)));
        shown.map(|(id, ground)| (id, ground.revision)).collect()
    }

    /// Picks what to draw of each ground.
    pub(super) fn gather(
        &mut self,
        queue: &wgpu::Queue,
        ids: &[GroundId],
        view: &View,
    ) -> Vec<Spread> {
        let mut out = Vec::new();
        for &id in ids {
            let Ok(ground) = self.get_mut(id) else {
                continue;
            };
            if let Body::Wide(wide) = &mut ground.body {
                if !wide.tiles.is_whole() {
                    continue;
                }
                if std::mem::take(&mut wide.tiles.stale) {
                    let windows: PackedWindows = wide.tiles.packed();
                    let at = size_of::<Land>() as u64;
                    queue.write_buffer(&ground.data, at, bytes_of(&windows));
                }
            }
            let [lo, hi] = ground.shape().span();
            let eye = view.eye;
            let (at, above, along) = if view.parallel {
                ([0.0; 2], view.looks_away(eye), 0.0)
            } else {
                (
                    [eye[0], eye[2]],
                    (eye[1] - hi).max(lo - eye[1]).max(0.0),
                    1.0,
                )
            };
            let sight = Sight {
                at,
                above: above * above,
                along,
            };
            let packed = [sight.at[0], sight.at[1], sight.above, sight.along];
            if ground.sight != Some(packed) {
                ground.sight = Some(packed);
                queue.write_buffer(&ground.data, SIGHT, bytes_of(&packed));
            }
            let mut pieces = ground.shape().pieces(&sight);
            let wide = match &ground.body {
                Body::Grid(_) => false,
                Body::Wide(wide) => {
                    for placed in &mut pieces {
                        let Piece { column, row, step } = placed.piece;
                        placed.holed = wide.tiles.may_be_holed(column, row, PIECE * step);
                    }
                    true
                }
            };
            out.push(Spread { id, wide, pieces });
        }
        out
    }

    /// Corners of the part of all ground within `reach` metres of `eye`, for the depth of shadow
    /// maps. They only move every sixteen metres.
    pub(super) fn corners(
        &self,
        spreads: &[Spread],
        eye: Vec3,
        reach: f32,
    ) -> impl Iterator<Item = (Vec3, f32)> {
        const STEP: f32 = 16.0;
        let grounds = spreads.iter().filter_map(|s| self.get(s.id));
        let around = [eye[0], eye[2]].map(|v| {
            let v = (v / STEP).round() * STEP;
            [v - reach - STEP, v + reach + STEP]
        });
        let corners: Vec<_> = grounds
            .flat_map(|ground| {
                let f = ground.shape();
                let sides = [(f.center[0], f.size[0]), (f.center[2], f.size[1])];
                let [x, z] = std::array::from_fn(|k| {
                    let (center, size) = sides[k];
                    let (lo, hi) = (center - 0.5 * size, center + 0.5 * size);
                    around[k].map(|v| v.clamp(lo, hi))
                });
                let y = f.span();
                (0..8).map(move |i| ([x[i & 1], y[i >> 1 & 1], z[i >> 2]], 0.0))
            })
            .collect();
        corners.into_iter()
    }

    /// Appends the pieces that pass `wanted` to `stream`.
    pub(super) fn batch(
        spreads: &[Spread],
        wanted: impl Fn(Vec3, f32) -> bool,
        stream: &mut Vec<Piece>,
    ) -> Vec<GroundBatch> {
        let mut out = Vec::new();
        for spread in spreads {
            for holed in [false, true] {
                let from = stream.len() as u32;
                let kept = spread.pieces.iter().filter(|p| p.holed == holed);
                let kept = kept.filter(|p| wanted(p.center, p.radius));
                stream.extend(kept.map(|p| p.piece));
                let pieces = from..stream.len() as u32;
                if !pieces.is_empty() {
                    out.push(GroundBatch {
                        id: spread.id,
                        wide: spread.wide,
                        holed,
                        pieces,
                    });
                }
            }
        }
        out
    }

    /// Brings the smaller levels of what has changed up to date.
    pub(super) fn refresh(
        &mut self,
        ctx: &GpuContext,
        layouts: &Layouts,
        loader: &ModelLoader,
        spreads: &[Spread],
        encoder: &mut wgpu::CommandEncoder,
    ) {
        for spread in spreads {
            if let Ok(ground) = self.get_mut(spread.id)
                && let Body::Grid(ground) = &mut ground.body
            {
                for texture in std::mem::take(&mut ground.stale) {
                    loader.pipelines().halve(ctx, layouts, encoder, &texture);
                }
            }
        }
    }

    /// Draws batches with bind group 0 in place, and for the scene also group 1.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass,
        stage: Stage,
        batches: &[GroundBatch],
        stream: Option<&wgpu::Buffer>,
        without: u32,
    ) {
        let (Some(tools), Some(stream), false) = (&self.tools, stream, batches.is_empty()) else {
            return;
        };
        pass.set_vertex_buffer(0, stream.slice(..));
        pass.set_index_buffer(tools.indices.slice(..), wgpu::IndexFormat::Uint16);
        for batch in batches {
            let tools = if batch.wide { &self.wide } else { &self.grid };
            let pipeline = (tools.get()).and_then(|t| t.get(stage, batch.holed, without));
            let (Some(ground), Some(pipeline)) = (self.get(batch.id), pipeline) else {
                continue;
            };
            pass.set_pipeline(&pipeline);
            match stage {
                Stage::Scene | Stage::Wire => pass.set_bind_group(2, &ground.whole, &[]),
                _ => pass.set_bind_group(1, &ground.shape, &[]),
            }
            pass.draw_indexed(0..PIECE_INDICES, 0, batch.pieces.clone());
        }
    }
}

impl GroundBatch {
    pub(super) const fn triangles(&self) -> u64 {
        (self.pieces.end - self.pieces.start) as u64 * PIECE_INDICES as u64 / 3
    }
}

/// Four shares to a texel in each of two textures.
fn split_shares(shares: &[u8], layers: usize) -> [Vec<u8>; 2] {
    [0, 4].map(|first| {
        let points = shares.chunks_exact(layers);
        let texel = |point: &[u8]| {
            std::array::from_fn::<u8, 4, _>(|k| point.get(first + k).copied().unwrap_or(0))
        };
        points.flat_map(texel).collect()
    })
}

fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, region: Region, bytes: &[u8]) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            origin: wgpu::Origin3d {
                x: region.column,
                y: region.row,
                z: 0,
            },
            ..texture.as_image_copy()
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some((bytes.len() / region.rows as usize) as u32),
            rows_per_image: None,
        },
        extent(region.columns, region.rows, 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bumpy(columns: u32, rows: u32) -> Vec<f32> {
        let height = |i: u32| {
            let (x, y) = ((i % columns) as f32, (i / columns) as f32);
            (x * 0.31).sin() * 3.0 + (y * 0.17).cos() * 5.0 + 0.01 * x
        };
        (0..columns * rows).map(height).collect()
    }

    fn field(columns: u32, rows: u32) -> Field {
        Field::new(&Ground {
            center: [3.0, 1.0, -2.0],
            size: [(columns - 1) as f32 * 0.5, (rows - 1) as f32 * 0.5],
            columns,
            rows,
            heights: &bumpy(columns, rows),
            layers: &[],
            mix: None,
        })
    }

    #[test]
    fn pieces_cover_every_cell_once_and_neighbours_fit() {
        for (columns, rows) in [(2, 2), (257, 257), (300, 71), (1025, 513)] {
            let field = field(columns, rows);
            for at in [[0.0, 0.0], [70.0, -100.0], [900.0, 30.0]] {
                let sight = Sight {
                    at,
                    above: 9.0,
                    along: 1.0,
                };
                let across = columns as usize - 1;
                let mut steps = vec![0; across * (rows as usize - 1)];
                for placed in field.shape.pieces(&sight) {
                    let Placed {
                        piece,
                        center,
                        radius,
                        half,
                        ..
                    } = placed;
                    let side = PIECE * piece.step;
                    for row in piece.row..(piece.row + side).min(rows - 1) {
                        for column in piece.column..(piece.column + side).min(columns - 1) {
                            let slot = &mut steps[row as usize * across + column as usize];
                            assert_eq!(*slot, 0, "{column} {row} twice");
                            *slot = piece.step;
                            let p = [
                                3.0 + (column as f32 - 0.5 * (columns - 1) as f32) * 0.5,
                                1.0 + field.heights[(row * columns + column) as usize],
                                -2.0 + (row as f32 - 0.5 * (rows - 1) as f32) * 0.5,
                            ];
                            let away = sub(p, center);
                            assert!(dot(away, away).sqrt() <= radius * 1.0001);
                            assert!((0..3).all(|k| away[k].abs() <= half[k] * 1.0001));
                        }
                    }
                }
                assert!(steps.iter().all(|&s| s > 0));
                let fits = |a: u32, b: u32| a.max(b) <= 2 * a.min(b);
                assert!(
                    steps
                        .chunks(across)
                        .all(|row| row.windows(2).all(|w| fits(w[0], w[1])))
                );
                let below = steps[across..].iter();
                assert!(steps.iter().zip(below).all(|(&a, &b)| fits(a, b)));
            }
        }
    }

    #[test]
    fn a_change_leaves_the_same_field_as_a_new_one() {
        let (columns, rows) = (200, 131);
        let mut changed = field(columns, rows);
        let region = Region {
            column: 60,
            row: 64,
            columns: 37,
            rows: 67,
        };
        let raised: Vec<f32> = (0..region.points())
            .map(|i| 40.0 + i as f32 * 0.1)
            .collect();
        changed.put(region, &raised);
        let mut heights = bumpy(columns, rows);
        for (i, h) in raised.iter().enumerate() {
            let (x, y) = (i as u32 % region.columns, i as u32 / region.columns);
            heights[((region.row + y) * columns + region.column + x) as usize] = *h;
        }
        let fresh = Field::new(&Ground {
            center: changed.shape.center,
            size: changed.shape.size,
            columns,
            rows,
            heights: &heights,
            layers: &[],
            mix: None,
        });
        assert_eq!(changed.heights, fresh.heights);
        for (a, b) in changed.shape.levels.iter().zip(&fresh.shape.levels) {
            assert_eq!(a.spans, b.spans);
        }
        assert!(region.check(columns, rows).is_ok());
        assert!(Region { row: 65, ..region }.check(columns, rows).is_err());
        let around = region.grown(columns, rows);
        assert_eq!((around.column, around.row), (59, 63));
        assert_eq!((around.columns, around.rows), (39, 68));
    }

    #[test]
    fn slopes_of_a_plane_are_exact() {
        let heights: Vec<f32> = (0..9 * 5)
            .map(|i| (i % 9) as f32 - (i / 9) as f32)
            .collect();
        let field = Field::new(&Ground {
            center: [0.0; 3],
            size: [16.0, 2.0],
            columns: 9,
            rows: 5,
            heights: &heights,
            layers: &[],
            mix: None,
        });
        let expected = [half(0.5), half(-2.0)];
        assert!(field.slopes(field.whole()).iter().all(|s| *s == expected));
    }

    #[test]
    fn the_shader_has_the_same_layout() {
        let span = |module: &str, name: &str| {
            let module = wgpu::naga::front::wgsl::parse_str(&super::super::pipelines::source(
                Sampling::Four,
                module,
            ))
            .expect("a module that has been checked");
            let mut types = module.types.iter();
            types.find_map(|(_, t)| match &t.inner {
                wgpu::naga::TypeInner::Struct { span, .. } if t.name.as_deref() == Some(name) => {
                    Some(*span as usize)
                }
                _ => None,
            })
        };
        assert_eq!(span("ground", "Land"), Some(size_of::<Land>()));
        let wide = size_of::<Land>() + size_of::<PackedWindows>();
        assert_eq!(span("wide ground", "Wide"), Some(wide));
    }
}
