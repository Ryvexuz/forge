//! Ground that is too large for the graphics card, of which it has the tiles near the eye.
//!
//! The ground is cut into tiles of 128 by 128 cells. In each further level of detail points are
//! twice as far apart, so one tile covers four of the level before. The card holds 8 by 8 tiles of
//! every level around the eye, and all tiles of the last one. wide.wgsl looks up each point in the
//! finest level that has it. Whoever owns the ground asks [`super::SceneRenderer::wanted_tiles`]
//! what is missing, makes that ready with a [`TileLoader`] on another thread, and hands it over.
use super::describe::is_finite;
use super::ground::{GroundId, GroundLayer, check_layers};
use super::pipelines::Layouts;
use super::renderer::{bind, extent, guarded, texture};
use super::texture::half;
use crate::{GpuContext, GpuError};
use bytemuck::{Pod, Zeroable, cast_slice};
use std::sync::Arc;

/// Cells along a side of a tile.
pub const WIDE_TILE: u32 = 128;
/// Points along a side of what is handed over of a tile: one for each corner of its cells, and one
/// more all around.
pub const WIDE_TILE_POINTS: u32 = WIDE_TILE + 3;
/// Most tiles along a side of a ground.
pub const MAX_WIDE_TILES: u32 = 256;
/// Tiles along a side of what the card holds of a level.
const AROUND: u32 = 8;
const MAX_LEVELS: usize = 6;
/// Heights are kept in steps of this many metres.
const STEP: f32 = 1.0 / 512.0;
const POINTS: usize = (WIDE_TILE_POINTS * WIDE_TILE_POINTS) as usize;
/// Tiles that the eye may move past the place where what is around it changes. With this, there
/// are always 3.25 tiles to each side. wide.wgsl relies on that.
const SLACK: f32 = 0.25;

/// Ground with tiles that come and go. See [`super::SceneRenderer::add_wide_ground`].
#[derive(Clone, Copy, Debug)]
pub struct WideGround<'a> {
    /// Middle of the ground. Heights count from its Y.
    pub center: [f32; 3],
    /// Metres along X and Z.
    pub size: [f32; 2],
    /// Tiles along each side, up to [`MAX_WIDE_TILES`].
    pub tiles: u32,
    /// As in [`super::Ground`]. How much there is of each comes with the tiles.
    pub layers: &'a [GroundLayer<'a>],
    /// Lowest and highest point of each tile of the finest level, row by row.
    pub spans: &'a [[f32; 2]],
}

impl WideGround<'_> {
    pub(super) fn check(&self, limit: u32) -> Result<(), String> {
        if !(1..=MAX_WIDE_TILES).contains(&self.tiles) {
            return Err(format!(
                "ground of {} tiles along a side, and not 1 to {MAX_WIDE_TILES}",
                self.tiles
            ));
        }
        let sound = |v: f32| v.is_finite() && v > 0.0;
        if !is_finite(self.center) || !self.size.into_iter().all(sound) {
            return Err(format!("ground of {:?} m at {:?}", self.size, self.center));
        }
        let count = (self.tiles * self.tiles) as usize;
        if self.spans.len() != count {
            let given = self.spans.len();
            return Err(format!("{given} spans for ground of {count} tiles"));
        }
        let fits = |[low, high]: &[f32; 2]| low <= high && low.abs().max(high.abs()) < 1e6;
        if let Some(span) = self.spans.iter().find(|span| !fits(span)) {
            return Err(format!("ground with heights from {span:?}"));
        }
        check_layers(self.layers, limit)
    }
}

/// Names a tile of a [`WideGround`]. Level 0 is the finest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WideTile {
    pub level: u32,
    pub column: u32,
    pub row: u32,
}

/// What a tile looks like: [`WIDE_TILE_POINTS`] rows of as many points. The point `(1, 1)` is the
/// first corner of the tile. In a coarser level each point has to have the height that it has in
/// the finer one, or cracks open between them.
#[derive(Clone, Copy, Debug)]
pub struct WideTileData<'a> {
    pub heights: &'a [f32],
    /// One byte for every layer at each point. When it is empty, the first layer covers all.
    pub shares: &'a [u8],
    /// How much of the cell that begins at a point is missing, from 0 to 255. From half of it on
    /// it is not drawn. Empty without any holes.
    pub holes: &'a [u8],
}

/// How many levels ground of so many tiles along a side has.
pub(super) fn levels_of(tiles: u32) -> u32 {
    (0..).find(|&l| across(tiles, l) <= AROUND).unwrap_or(0) + 1
}

/// Tiles along a side of a level.
const fn across(tiles: u32, level: u32) -> u32 {
    tiles.div_ceil(1 << level)
}

/// Which tiles of one level are on the card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Window {
    first: [u32; 2],
    /// One bit for each, at the place where the card keeps it.
    there: u64,
    holed: u64,
}

const fn bit(column: u32, row: u32) -> u64 {
    1 << (row % AROUND * AROUND + column % AROUND)
}

impl Window {
    fn holds(&self, column: u32, row: u32) -> bool {
        let within = |at: u32, first: u32| (first..first + AROUND).contains(&at);
        within(column, self.first[0]) && within(row, self.first[1])
    }

    /// The tiles in it, of a level with so many along a side.
    fn tiles(self, across: u32) -> impl Iterator<Item = (u32, u32)> {
        let [columns, rows] = self.first.map(|f| f..(f + AROUND).min(across));
        rows.flat_map(move |row| columns.clone().map(move |column| (column, row)))
    }
}

/// The end of `Wide` in wide.wgsl, which changes as the eye moves.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct PackedWindows {
    middle: [f32; 4],
    windows: [[u32; 4]; MAX_LEVELS],
    holed: [[u32; 4]; MAX_LEVELS],
}

/// Which tiles of a ground are on the card.
pub(super) struct Tiles {
    tiles: u32,
    center: [f32; 2],
    size: [f32; 2],
    windows: Vec<Window>,
    middle: Option<[f32; 2]>,
    /// The card does not know all of this yet.
    pub stale: bool,
}

impl Tiles {
    pub(super) fn new(ground: &WideGround) -> Self {
        Self {
            tiles: ground.tiles,
            center: [ground.center[0], ground.center[2]],
            size: ground.size,
            windows: vec![Window::default(); levels_of(ground.tiles) as usize],
            middle: None,
            stale: true,
        }
    }

    const fn last(&self) -> u32 {
        self.windows.len() as u32 - 1
    }

    /// Brings what the card should have to where the eye is, and lists what is missing of it. What
    /// is needed first comes first: the coarser levels, and what is near.
    pub(super) fn follow(&mut self, eye: [f32; 2]) -> Vec<WideTile> {
        if self.middle != Some(eye) {
            self.middle = Some(eye);
            self.stale = true;
        }
        // In tiles of the finest level.
        let at: [f32; 2] = std::array::from_fn(|k| {
            let along = (eye[k] - self.center[k]) / self.size[k] + 0.5;
            along.clamp(0.0, 1.0) * self.tiles as f32
        });
        let mut out = Vec::new();
        for level in (0..=self.last()).rev() {
            let all = across(self.tiles, level);
            let window = &mut self.windows[level as usize];
            let old = *window;
            let at = at.map(|v| v / (1 << level) as f32);
            window.first = std::array::from_fn(|k| {
                let most = all.saturating_sub(AROUND);
                let best = (at[k].round() as u32).saturating_sub(AROUND / 2).min(most);
                let first = old.first[k].min(most);
                let off = at[k] - (first + AROUND / 2) as f32;
                // At a border of the ground there is nothing on the other side.
                let fits = off.abs() <= 0.5 + SLACK
                    || (off < 0.0 && first == 0)
                    || (off > 0.0 && first == most);
                if fits { first } else { best }
            });
            if window.first != old.first {
                let kept = old.tiles(all).filter(|&(c, r)| window.holds(c, r));
                let kept = kept.fold(0, |bits, (c, r)| bits | bit(c, r));
                window.there &= kept;
                window.holed &= kept;
            }
            let missing = window
                .tiles(all)
                .filter(|&(c, r)| window.there & bit(c, r) == 0);
            let from = out.len();
            out.extend(missing.map(|(column, row)| WideTile { level, column, row }));
            let away = |t: &WideTile| {
                let [x, z] = [t.column as f32 + 0.5 - at[0], t.row as f32 + 0.5 - at[1]];
                x * x + z * z
            };
            out[from..].sort_by(|a, b| away(a).total_cmp(&away(b)));
        }
        out
    }

    /// Whether a tile has a place on the card. It has to come after the coarser one that covers
    /// it: along the border of a tile, the card looks for its points in the coarser ones.
    pub(super) fn takes(&self, tile: WideTile) -> bool {
        let WideTile { level, column, row } = tile;
        let coarser = WideTile {
            level: level + 1,
            column: column / 2,
            row: row / 2,
        };
        let all = across(self.tiles, tile.level.min(self.last()));
        tile.level <= self.last()
            && tile.column.max(tile.row) < all
            && self.windows[tile.level as usize].holds(tile.column, tile.row)
            && (tile.level == self.last() || self.has(coarser))
    }

    pub(super) fn has(&self, tile: WideTile) -> bool {
        self.windows.get(tile.level as usize).is_some_and(|window| {
            window.holds(tile.column, tile.row) && window.there & bit(tile.column, tile.row) != 0
        })
    }

    pub(super) fn put(&mut self, tile: WideTile, holed: bool) {
        let window = &mut self.windows[tile.level as usize];
        let bit = bit(tile.column, tile.row);
        window.there |= bit;
        window.holed = if holed {
            window.holed | bit
        } else {
            window.holed & !bit
        };
        self.stale = true;
    }

    /// Whether there is something to draw everywhere.
    pub(super) fn is_whole(&self) -> bool {
        let (level, all) = (self.last(), across(self.tiles, self.last()));
        let window = self.windows[level as usize];
        window
            .tiles(all)
            .all(|(c, r)| window.there & bit(c, r) != 0)
    }

    /// Whether cells may be missing in a square of the finest cells.
    pub(super) fn may_be_holed(&self, column: u32, row: u32, side: u32) -> bool {
        (0..).zip(&self.windows).any(|(level, window)| {
            let tile = WIDE_TILE << level;
            let range = |from: u32, first: u32| {
                (from / tile).max(first)..=((from + side - 1) / tile).min(first + AROUND - 1)
            };
            let columns = range(column, window.first[0]);
            window.holed != 0
                && range(row, window.first[1])
                    .any(|r| (columns.clone()).any(|c| window.holed & bit(c, r) != 0))
        })
    }

    pub(super) fn packed(&self) -> PackedWindows {
        let mut out = PackedWindows::zeroed();
        let [x, z] = self.middle.unwrap_or(self.center);
        out.middle = [x, z, 0.0, 0.0];
        for (i, window) in self.windows.iter().enumerate() {
            let halves = |bits: u64| [bits as u32, (bits >> 32) as u32];
            let ([column, row], [low, high]) = (window.first, halves(window.there));
            out.windows[i] = [column, row, low, high];
            let [low, high] = halves(window.holed);
            out.holed[i] = [low, high, 0, 0];
        }
        out
    }
}

/// Where the card keeps the tiles: one layer for each level.
#[derive(Clone)]
pub(super) struct TileTextures {
    pub heights: wgpu::Texture,
    pub slopes: wgpu::Texture,
    pub shares: [wgpu::Texture; 2],
}

impl TileTextures {
    pub(super) fn new(device: &wgpu::Device, ground: &WideGround) -> Self {
        use wgpu::TextureFormat as Format;
        let side = AROUND * WIDE_TILE_POINTS;
        let levels = levels_of(ground.tiles);
        let make = |label, format, side, levels| {
            device.create_texture(&wgpu::TextureDescriptor {
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                ..texture(label, extent(side, side, levels), format, 1)
            })
        };
        let mix = |label, needed| {
            let (side, levels) = if needed { (side, levels) } else { (1, 1) };
            make(label, Format::Rgba8Unorm, side, levels)
        };
        let count = ground.layers.len();
        Self {
            heights: make("wide ground heights", Format::R32Uint, side, levels),
            slopes: make("wide ground slopes", Format::Rg16Float, side, levels),
            shares: [
                mix("wide ground mix", count > 1),
                mix("more wide ground mix", count > 4),
            ],
        }
    }

    pub(super) fn views(&self) -> [wgpu::TextureView; 4] {
        [
            &self.heights,
            &self.slopes,
            &self.shares[0],
            &self.shares[1],
        ]
        .map(|t| {
            t.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
        })
    }

    pub(super) fn shape(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        data: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let [heights, ..] = self.views();
        let entries = [
            data.as_entire_binding(),
            wgpu::BindingResource::TextureView(&heights),
        ];
        bind(device, "wide ground shape", &layouts.wide_shape, &entries)
    }
}

/// Makes tiles of one ground ready for the graphics card, on any thread. Get it from
/// [`super::SceneRenderer::tile_loader`].
#[derive(Clone)]
pub struct TileLoader {
    pub(super) ctx: Arc<GpuContext>,
    pub(super) ground: GroundId,
    pub(super) textures: TileTextures,
    pub(super) tiles: u32,
    pub(super) layers: usize,
    /// Metres between the finest points.
    pub(super) spacing: [f32; 2],
}

/// A tile that the card only has to copy. See [`super::SceneRenderer::take_tile`].
pub struct LoadedTile {
    pub(super) ground: GroundId,
    pub(super) tile: WideTile,
    pub(super) commands: wgpu::CommandBuffer,
    pub(super) bytes: u64,
    /// Lowest and highest points of its 4 by 4 pieces.
    pub(super) spans: [[f32; 2]; 16],
    pub(super) holed: bool,
}

impl std::fmt::Debug for TileLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileLoader")
            .field("ground", &self.ground)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LoadedTile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedTile")
            .field("tile", &self.tile)
            .finish_non_exhaustive()
    }
}

impl LoadedTile {
    #[must_use]
    pub const fn tile(&self) -> WideTile {
        self.tile
    }
}

/// A height and how much of its cell is missing, as the card has them.
fn pack_height(height: f32, hole: u8) -> u32 {
    let steps = (height / STEP).round() as i32;
    (steps << 8) as u32 | u32::from(hole)
}

/// Metres of height per metre along X and Z at each point of a tile.
fn slopes(heights: &[f32], tile: WideTile, tiles: u32, spacing: [f32; 2]) -> Vec<[u16; 2]> {
    let side = WIDE_TILE_POINTS as usize;
    let ends = (tiles * WIDE_TILE) >> tile.level;
    // The points next to one, of those that the ground has.
    let next = |i: usize, tile: u32| {
        let first = usize::from(tile == 0);
        let last = (ends - tile * WIDE_TILE + 1).min(WIDE_TILE_POINTS - 1) as usize;
        let i = i.clamp(first, last);
        [i.saturating_sub(1).max(first), (i + 1).min(last)]
    };
    let [dx, dz] = spacing.map(|v| v * (1 << tile.level) as f32);
    let mut out = Vec::with_capacity(heights.len());
    for z in 0..side {
        let [up, down] = next(z, tile.row);
        for x in 0..side {
            let [left, right] = next(x, tile.column);
            let across = heights[z * side + right] - heights[z * side + left];
            let along = heights[down * side + x] - heights[up * side + x];
            out.push([
                half(across / ((right - left) as f32 * dx)),
                half(along / ((down - up) as f32 * dz)),
            ]);
        }
    }
    out
}

/// Lowest and highest points of the 4 by 4 pieces of a tile.
fn spans(heights: &[f32]) -> [[f32; 2]; 16] {
    let (side, piece) = (WIDE_TILE_POINTS as usize, WIDE_TILE as usize / 4);
    std::array::from_fn(|i| {
        let (x, z) = (i % 4 * piece + 1, i / 4 * piece + 1);
        let rows = (z..=z + piece).flat_map(|z| &heights[z * side + x..=z * side + x + piece]);
        rows.fold([f32::INFINITY, f32::NEG_INFINITY], |[low, high], h| {
            [low.min(*h), high.max(*h)]
        })
    })
}

impl TileLoader {
    #[must_use]
    pub const fn ground(&self) -> GroundId {
        self.ground
    }

    /// Prepares a tile. Meant for a thread other than the one that draws.
    pub fn load(&self, tile: WideTile, data: &WideTileData) -> Result<LoadedTile, GpuError> {
        if let Some(reason) = self.ctx.lost() {
            return Err(GpuError::DeviceLost(reason));
        }
        self.check(tile, data).map_err(GpuError::InvalidInput)?;
        guarded(&self.ctx, || self.pack(tile, data))
    }

    fn check(&self, tile: WideTile, data: &WideTileData) -> Result<(), String> {
        if tile.level >= levels_of(self.tiles)
            || tile.column.max(tile.row) >= across(self.tiles, tile.level)
        {
            return Err(format!("the ground has no {tile:?}"));
        }
        let fits = |what: &str, count: usize, each: usize| {
            if count == POINTS * each || (count == 0 && what != "heights") {
                Ok(())
            } else {
                let expected = POINTS * each;
                Err(format!("{tile:?} has {count} {what} instead of {expected}"))
            }
        };
        fits("heights", data.heights.len(), 1)?;
        fits("shares", data.shares.len(), self.layers)?;
        fits("holes", data.holes.len(), 1)?;
        // What fits into the 24 bits of the card.
        match (data.heights.iter()).find(|h| h.is_nan() || h.abs() >= 16_383.0) {
            Some(h) => Err(format!("{tile:?} has a height of {h}")),
            None => Ok(()),
        }
    }

    fn pack(&self, tile: WideTile, data: &WideTileData) -> LoadedTile {
        let hole = |i: usize| data.holes.get(i).copied().unwrap_or(0);
        let heights: Vec<u32> = (data.heights.iter().enumerate())
            .map(|(i, h)| pack_height(*h, hole(i)))
            .collect();
        let slopes = slopes(data.heights, tile, self.tiles, self.spacing);
        let shares = |first: usize| -> Vec<[u8; 4]> {
            if data.shares.is_empty() {
                let whole = if first == 0 { 255 } else { 0 };
                return vec![[whole, 0, 0, 0]; POINTS];
            }
            let points = data.shares.chunks_exact(self.layers);
            points
                .map(|p| std::array::from_fn(|k| p.get(first + k).copied().unwrap_or(0)))
                .collect()
        };
        let mut parts: Vec<(&wgpu::Texture, Vec<u8>)> = vec![
            (&self.textures.heights, cast_slice(&heights).to_vec()),
            (&self.textures.slopes, cast_slice(&slopes).to_vec()),
        ];
        for (texture, first) in self.textures.shares.iter().zip([0, 4]) {
            if texture.width() > 1 {
                parts.push((texture, cast_slice(&shares(first)).to_vec()));
            }
        }

        let side = WIDE_TILE_POINTS as usize;
        let row = side * 4;
        let pitch = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let bytes = (parts.len() * side * pitch) as u64;
        let way = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile on its way"),
            size: bytes,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        let mut encoder = self.ctx.device.create_command_encoder(&Default::default());
        let mut view = (way.slice(..).get_mapped_range_mut()).expect("the buffer is mapped");
        for (i, (texture, texels)) in parts.iter().enumerate() {
            let at = i * side * pitch;
            for (z, texels) in texels.chunks_exact(row).enumerate() {
                let start = at + z * pitch;
                view.slice(start..start + row).copy_from_slice(texels);
            }
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &way,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: at as u64,
                        bytes_per_row: Some(pitch as u32),
                        rows_per_image: None,
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d {
                        x: tile.column % AROUND * WIDE_TILE_POINTS,
                        y: tile.row % AROUND * WIDE_TILE_POINTS,
                        z: tile.level,
                    },
                    ..texture.as_image_copy()
                },
                extent(WIDE_TILE_POINTS, WIDE_TILE_POINTS, 1),
            );
        }
        drop(view);
        way.unmap();
        LoadedTile {
            ground: self.ground,
            tile,
            commands: encoder.finish(),
            bytes,
            spans: spans(data.heights),
            holed: data.holes.iter().any(|share| *share > 127),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiles(count: u32) -> Tiles {
        Tiles::new(&WideGround {
            center: [10.0, 0.0, -20.0],
            size: [count as f32 * 128.0; 2],
            tiles: count,
            layers: &[],
            spans: &[],
        })
    }

    /// Goes to a place and takes the first `most` tiles that are missing.
    fn go(tiles: &mut Tiles, eye: [f32; 2], most: usize) -> usize {
        let missing = tiles.follow(eye);
        let mut taken = 0;
        for tile in missing.iter().take(most) {
            assert!(tiles.takes(*tile), "{tile:?}");
            tiles.put(*tile, false);
            taken += 1;
        }
        taken
    }

    #[test]
    fn levels_end_where_everything_fits() {
        assert_eq!([1, 8, 9, 64, 65, 256].map(levels_of), [1, 1, 2, 4, 5, 6]);
    }

    #[test]
    fn a_tile_on_the_card_always_has_the_coarser_ones_too() {
        for count in [5, 9, 23, 64, 256] {
            let mut tiles = tiles(count);
            let half = count as f32 * 64.0;
            for n in 0..400_u32 {
                // Along a curve through all of the ground and past its borders, with some leaps.
                let t = (n / 50 * 700 + n) as f32;
                let eye = [
                    10.0 + (t * 0.011).sin() * half * 1.1,
                    -20.0 + (t * 0.017).cos() * half * 1.1,
                ];
                go(&mut tiles, eye, 5);
                for level in 0..tiles.last() {
                    let window = tiles.windows[level as usize];
                    let there = window.tiles(across(count, level));
                    for (column, row) in there.filter(|&(c, r)| window.there & bit(c, r) != 0) {
                        assert!(tiles.takes(WideTile { level, column, row }), "{count} {n}");
                    }
                }
            }
        }
    }

    #[test]
    fn there_is_enough_around_the_eye_and_little_comes_twice() {
        let mut tiles = tiles(64);
        assert!(!tiles.is_whole());
        assert_eq!(go(&mut tiles, [10.0, -20.0], usize::MAX), 4 * 64);
        assert!(tiles.is_whole());
        // Back and forth over the place where a row of tiles comes in.
        let mut came = 0;
        for n in 0..50 {
            let x = 10.0 + 64.0 + if n % 2 == 0 { 20.0 } else { -20.0 };
            came += go(&mut tiles, [x, -20.0], usize::MAX);
        }
        assert_eq!(came, 0);
        for n in 0..3000 {
            let eye = [10.0 + n as f32, -20.0 + n as f32 * 0.7];
            go(&mut tiles, eye, usize::MAX);
            for (level, window) in tiles.windows.iter().enumerate() {
                let tile = (128 << level) as f32;
                let all = across(64, level as u32);
                for k in 0..2 {
                    let at = (eye[k] - tiles.center[k]) / tile + all as f32 * 0.5;
                    let (first, end) = (window.first[k], window.first[k] + AROUND);
                    assert!(first == 0 || at - first as f32 >= 3.25 - 1e-3);
                    assert!(end >= all || end as f32 - at >= 3.25 - 1e-3);
                }
            }
        }
    }

    #[test]
    fn a_hole_is_found_in_every_piece_above_it() {
        let mut tiles = tiles(16);
        go(&mut tiles, [10.0, -20.0], usize::MAX);
        assert!(!tiles.may_be_holed(0, 0, 2048));
        let tile = WideTile {
            level: 0,
            column: 9,
            row: 6,
        };
        tiles.put(tile, true);
        assert!(tiles.may_be_holed(9 * 128 + 96, 6 * 128, 32));
        assert!(tiles.may_be_holed(1024, 512, 512));
        assert!(!tiles.may_be_holed(8 * 128, 6 * 128, 128));
        assert!(!tiles.may_be_holed(10 * 128, 6 * 128, 32));
        tiles.put(tile, false);
        assert!(!tiles.may_be_holed(0, 0, 2048));
    }

    #[test]
    fn slopes_and_spans_of_a_plane_are_exact() {
        let side = WIDE_TILE_POINTS as usize;
        let tile = WideTile {
            level: 1,
            column: 0,
            row: 1,
        };
        // Two metres up for each point along X, one down along Z. Points outside of the ground
        // repeat the outermost ones.
        let height = |i: usize| {
            let (x, z) = ((i % side).max(1), (i / side).min(side - 2));
            2.0 * x as f32 - z as f32
        };
        let heights: Vec<f32> = (0..POINTS).map(height).collect();
        let slopes = slopes(&heights, tile, 4, [0.5, 0.25]);
        for z in 1..side - 1 {
            for x in 1..side - 1 {
                assert_eq!(slopes[z * side + x], [half(2.0), half(-2.0)], "{x} {z}");
            }
        }
        let spans = spans(&heights);
        assert_eq!(spans[0], [2.0 - 33.0, 66.0 - 1.0]);
        assert_eq!(spans[15], [2.0 * 97.0 - 129.0, 2.0 * 129.0 - 97.0]);
    }

    #[test]
    fn heights_keep_their_sign_next_to_a_hole() {
        for (height, hole) in [(-1.5, 0), (-16_382.0, 255), (16_382.0, 7), (0.25, 128)] {
            let packed = pack_height(height, hole);
            assert_eq!((packed as i32 >> 8) as f32 * STEP, height);
            assert_eq!(packed & 255, u32::from(hole));
        }
    }
}
