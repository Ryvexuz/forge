//! Dirty-tile tracking, tile-clipped dab/smudge rendering, and sparse tiled canvases.
//!
//! All clipped and tiled operations evaluate coverage and straight-alpha
//! compositing in the exact same floating-point order as [`crate::dab::RoundDab::stamp`]
//! and [`crate::smudge::smudge_stroke`], guaranteeing bit-for-bit equivalence
//! against full-canvas rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::dab::{DabError, RoundDab};
use crate::pressure::TiltEllipse;
use crate::smudge::MIX;

/// Default square tile edge length in pixels.
pub const DEFAULT_TILE_SIZE: usize = 64;

/// Validation errors for tile geometry, clips, tilt ellipses, and pixel buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileError {
    InvalidTileSize,
    InvalidCanvas,
    InvalidTileCoord,
    InvalidClip,
    InvalidTilt,
    CanvasMismatch,
    Dab(DabError),
}

impl fmt::Display for TileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTileSize => f.write_str("tile size must be greater than zero"),
            Self::InvalidCanvas => {
                f.write_str("canvas dimensions must be positive and fit an RGBA8 buffer")
            }
            Self::InvalidTileCoord => f.write_str("tile coordinate is out of canvas grid bounds"),
            Self::InvalidClip => f.write_str("clip rectangle is out of canvas bounds or overflows"),
            Self::InvalidTilt => f.write_str(
                "tilt ellipse must have finite positive major_axis, finite non-negative minor_axis, and finite angle",
            ),
            Self::CanvasMismatch => {
                f.write_str("dirty tile trackers must share canvas dimensions and tile size")
            }
            Self::Dab(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for TileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dab(err) => Some(err),
            _ => None,
        }
    }
}

impl From<DabError> for TileError {
    fn from(value: DabError) -> Self {
        Self::Dab(value)
    }
}

/// Zero-based tile index on a regular 2D tile grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileCoord {
    pub x: usize,
    pub y: usize,
}

impl TileCoord {
    pub const fn new(x: usize, y: usize) -> Self {
        Self { x, y }
    }

    /// Returns the tile coordinate containing pixel `(px, py)`.
    pub fn from_pixel(px: usize, py: usize, tile_size: usize) -> Result<Self, TileError> {
        if tile_size == 0 {
            return Err(TileError::InvalidTileSize);
        }
        Ok(Self {
            x: px / tile_size,
            y: py / tile_size,
        })
    }

    /// Computes this tile's pixel rectangle clamped to `(canvas_width, canvas_height)`.
    pub fn pixel_rect(
        self,
        tile_size: usize,
        canvas_width: usize,
        canvas_height: usize,
    ) -> Result<TileRect, TileError> {
        validate_grid(canvas_width, canvas_height, tile_size)?;
        let grid_w = canvas_width.div_ceil(tile_size);
        let grid_h = canvas_height.div_ceil(tile_size);
        if self.x >= grid_w || self.y >= grid_h {
            return Err(TileError::InvalidTileCoord);
        }
        let x = self.x * tile_size;
        let y = self.y * tile_size;
        let width = tile_size.min(canvas_width - x);
        let height = tile_size.min(canvas_height - y);
        Ok(TileRect {
            x,
            y,
            width,
            height,
        })
    }
}

/// Axis-aligned pixel rectangle in canvas coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl TileRect {
    pub const fn new(x: usize, y: usize, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Constructs a rectangle from half-open pixel bounds `[x0, x1) × [y0, y1)`.
    pub fn from_bounds(x0: usize, y0: usize, x1: usize, y1: usize) -> Option<Self> {
        let width = x1.checked_sub(x0)?;
        let height = y1.checked_sub(y0)?;
        Some(Self {
            x: x0,
            y: y0,
            width,
            height,
        })
    }

    pub fn right(self) -> Option<usize> {
        self.x.checked_add(self.width)
    }

    pub fn bottom(self) -> Option<usize> {
        self.y.checked_add(self.height)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn contains(self, px: usize, py: usize) -> bool {
        let Some(right) = self.right() else {
            return false;
        };
        let Some(bottom) = self.bottom() else {
            return false;
        };
        px >= self.x && px < right && py >= self.y && py < bottom
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right()?.min(other.right()?);
        let y1 = self.bottom()?.min(other.bottom()?);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        Some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub fn union(self, other: Self) -> Option<Self> {
        if self.is_empty() {
            return Some(other);
        }
        if other.is_empty() {
            return Some(self);
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right()?.max(other.right()?);
        let y1 = self.bottom()?.max(other.bottom()?);
        Some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub fn rgba_len(self) -> Option<usize> {
        self.width
            .checked_mul(self.height)
            .and_then(|pixels| pixels.checked_mul(4))
    }
}

/// Paired tile coordinate and clamped canvas-space pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileClip {
    pub coord: TileCoord,
    pub rect: TileRect,
}

impl TileClip {
    pub fn for_tile(
        coord: TileCoord,
        tile_size: usize,
        canvas_width: usize,
        canvas_height: usize,
    ) -> Result<Self, TileError> {
        let rect = coord.pixel_rect(tile_size, canvas_width, canvas_height)?;
        Ok(Self { coord, rect })
    }
}

/// Enumerates all tile clips covering a canvas in row-major tile order.
pub fn iter_tile_clips(
    canvas_width: usize,
    canvas_height: usize,
    tile_size: usize,
) -> Result<Vec<TileClip>, TileError> {
    validate_grid(canvas_width, canvas_height, tile_size)?;
    let grid_w = canvas_width.div_ceil(tile_size);
    let grid_h = canvas_height.div_ceil(tile_size);
    let mut clips = Vec::with_capacity(grid_w * grid_h);
    for ty in 0..grid_h {
        for tx in 0..grid_w {
            let coord = TileCoord::new(tx, ty);
            clips.push(TileClip::for_tile(
                coord,
                tile_size,
                canvas_width,
                canvas_height,
            )?);
        }
    }
    Ok(clips)
}

/// Tracks the exact set of dirty tiles for a canvas of fixed dimensions and tile size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirtyTiles {
    tile_size: usize,
    canvas_width: usize,
    canvas_height: usize,
    tiles: BTreeSet<TileCoord>,
}

impl DirtyTiles {
    pub fn new(
        canvas_width: usize,
        canvas_height: usize,
        tile_size: usize,
    ) -> Result<Self, TileError> {
        validate_grid(canvas_width, canvas_height, tile_size)?;
        Ok(Self {
            tile_size,
            canvas_width,
            canvas_height,
            tiles: BTreeSet::new(),
        })
    }

    pub const fn tile_size(&self) -> usize {
        self.tile_size
    }

    pub const fn canvas_width(&self) -> usize {
        self.canvas_width
    }

    pub const fn canvas_height(&self) -> usize {
        self.canvas_height
    }

    pub const fn grid_width(&self) -> usize {
        self.canvas_width.div_ceil(self.tile_size)
    }

    pub const fn grid_height(&self) -> usize {
        self.canvas_height.div_ceil(self.tile_size)
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn clear(&mut self) {
        self.tiles.clear();
    }

    pub fn contains(&self, coord: TileCoord) -> bool {
        self.tiles.contains(&coord)
    }

    /// Marks a single tile coordinate dirty. Returns `true` if newly inserted.
    pub fn mark_tile(&mut self, coord: TileCoord) -> Result<bool, TileError> {
        if coord.x >= self.grid_width() || coord.y >= self.grid_height() {
            return Err(TileError::InvalidTileCoord);
        }
        Ok(self.tiles.insert(coord))
    }

    /// Marks the tile containing pixel `(px, py)` dirty.
    pub fn mark_pixel(&mut self, px: usize, py: usize) -> Result<bool, TileError> {
        if px >= self.canvas_width || py >= self.canvas_height {
            return Err(TileError::InvalidClip);
        }
        let coord = TileCoord::new(px / self.tile_size, py / self.tile_size);
        Ok(self.tiles.insert(coord))
    }

    /// Marks every tile intersecting `rect` (which must lie within the canvas).
    /// Returns the number of newly marked tiles.
    pub fn mark_rect(&mut self, rect: TileRect) -> Result<usize, TileError> {
        validate_clip(rect, self.canvas_width, self.canvas_height)?;
        if rect.is_empty() {
            return Ok(0);
        }
        let tx0 = rect.x / self.tile_size;
        let ty0 = rect.y / self.tile_size;
        let tx1 = (rect.x + rect.width - 1) / self.tile_size;
        let ty1 = (rect.y + rect.height - 1) / self.tile_size;
        let mut added = 0;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if self.tiles.insert(TileCoord::new(tx, ty)) {
                    added += 1;
                }
            }
        }
        Ok(added)
    }

    /// Marks every tile containing at least one pixel with nonzero [`RoundDab`] coverage.
    pub fn mark_dab(&mut self, dab: &RoundDab, center: [f64; 2]) -> Result<usize, TileError> {
        if !center.iter().all(|v| v.is_finite()) {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        let radius = dab.radius();
        if radius == 0.0 || dab.opacity() == 0.0 {
            return Ok(0);
        }
        let full = TileRect::new(0, 0, self.canvas_width, self.canvas_height);
        let Some((x0, x1, y0, y1)) = clipped_box(center, radius, radius, full) else {
            return Ok(0);
        };
        let tx0 = x0 / self.tile_size;
        let tx1 = (x1 - 1) / self.tile_size;
        let ty0 = y0 / self.tile_size;
        let ty1 = (y1 - 1) / self.tile_size;
        let mut added = 0;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let coord = TileCoord::new(tx, ty);
                if self.tiles.contains(&coord) {
                    continue;
                }
                let rx0 = x0.max(tx * self.tile_size);
                let rx1 = x1.min((tx + 1) * self.tile_size);
                let ry0 = y0.max(ty * self.tile_size);
                let ry1 = y1.min((ty + 1) * self.tile_size);
                'tile: for py in ry0..ry1 {
                    for px in rx0..rx1 {
                        if dab.alpha_at(px as f64 - center[0], py as f64 - center[1]) > 0.0 {
                            if self.tiles.insert(coord) {
                                added += 1;
                            }
                            break 'tile;
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    /// Marks every tile containing at least one pixel with nonzero tilted-dab coverage.
    pub fn mark_tilted_dab(
        &mut self,
        dab: &RoundDab,
        tilt: &TiltEllipse,
        center: [f64; 2],
    ) -> Result<usize, TileError> {
        validate_tilt(tilt)?;
        if !center.iter().all(|v| v.is_finite()) {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        if dab.radius() == 0.0 || dab.opacity() == 0.0 || tilt.minor_axis == 0.0 {
            return Ok(0);
        }
        let (rx, ry) = tilted_half_extents(dab, tilt);
        let full = TileRect::new(0, 0, self.canvas_width, self.canvas_height);
        let Some((x0, x1, y0, y1)) = clipped_box(center, rx, ry, full) else {
            return Ok(0);
        };
        let tx0 = x0 / self.tile_size;
        let tx1 = (x1 - 1) / self.tile_size;
        let ty0 = y0 / self.tile_size;
        let ty1 = (y1 - 1) / self.tile_size;
        let mut added = 0;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let coord = TileCoord::new(tx, ty);
                if self.tiles.contains(&coord) {
                    continue;
                }
                let rx0 = x0.max(tx * self.tile_size);
                let rx1 = x1.min((tx + 1) * self.tile_size);
                let ry0 = y0.max(ty * self.tile_size);
                let ry1 = y1.min((ty + 1) * self.tile_size);
                'tile: for py in ry0..ry1 {
                    for px in rx0..rx1 {
                        if tilted_alpha_unchecked(
                            dab,
                            tilt,
                            px as f64 - center[0],
                            py as f64 - center[1],
                        ) > 0.0
                        {
                            if self.tiles.insert(coord) {
                                added += 1;
                            }
                            break 'tile;
                        }
                    }
                }
            }
        }
        Ok(added)
    }

    /// Merges dirty tiles from another tracker with matching dimensions and tile size.
    pub fn extend_from(&mut self, other: &Self) -> Result<(), TileError> {
        if self.tile_size != other.tile_size
            || self.canvas_width != other.canvas_width
            || self.canvas_height != other.canvas_height
        {
            return Err(TileError::CanvasMismatch);
        }
        self.tiles.extend(other.tiles.iter().copied());
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = TileCoord> + '_ {
        self.tiles.iter().copied()
    }

    pub fn coords(&self) -> Vec<TileCoord> {
        self.tiles.iter().copied().collect()
    }

    /// Returns each dirty tile paired with its clamped pixel rectangle.
    pub fn tile_clips(&self) -> Vec<TileClip> {
        self.tiles
            .iter()
            .map(|&coord| {
                let x = coord.x * self.tile_size;
                let y = coord.y * self.tile_size;
                TileClip {
                    coord,
                    rect: TileRect {
                        x,
                        y,
                        width: self.tile_size.min(self.canvas_width - x),
                        height: self.tile_size.min(self.canvas_height - y),
                    },
                }
            })
            .collect()
    }

    /// Inclusive `(min, max)` tile coordinates spanning all dirty tiles, if any.
    pub fn bounding_tile_coords(&self) -> Option<(TileCoord, TileCoord)> {
        let mut iter = self.tiles.iter().copied();
        let first = iter.next()?;
        let (mut min_x, mut min_y) = (first.x, first.y);
        let (mut max_x, mut max_y) = (first.x, first.y);
        for coord in iter {
            min_x = min_x.min(coord.x);
            min_y = min_y.min(coord.y);
            max_x = max_x.max(coord.x);
            max_y = max_y.max(coord.y);
        }
        Some((TileCoord::new(min_x, min_y), TileCoord::new(max_x, max_y)))
    }

    /// Tight canvas-space pixel bounding box enclosing all dirty tiles, if any.
    pub fn bounding_pixel_rect(&self) -> Option<TileRect> {
        let (min_tile, max_tile) = self.bounding_tile_coords()?;
        let x0 = min_tile.x * self.tile_size;
        let y0 = min_tile.y * self.tile_size;
        let x1 = ((max_tile.x + 1) * self.tile_size).min(self.canvas_width);
        let y1 = ((max_tile.y + 1) * self.tile_size).min(self.canvas_height);
        TileRect::from_bounds(x0, y0, x1, y1)
    }

    /// Drains and returns all dirty tile coordinates in deterministic order.
    pub fn take(&mut self) -> Vec<TileCoord> {
        std::mem::take(&mut self.tiles).into_iter().collect()
    }
}

/// Evaluates source alpha of a tilted elliptical dab at displacement `(dx, dy)`
/// from its center.
///
/// When `tilt.major_axis == 1.0 && tilt.minor_axis == 1.0`, this reduces
/// bit-for-bit to [`RoundDab::alpha_at`].
pub fn tilted_alpha_at(
    dab: &RoundDab,
    tilt: &TiltEllipse,
    dx: f64,
    dy: f64,
) -> Result<f64, TileError> {
    validate_tilt(tilt)?;
    Ok(tilted_alpha_unchecked(dab, tilt, dx, dy))
}

/// Stamps a tilted elliptical dab into a full canvas RGBA8 buffer.
pub fn stamp_tilted(
    dab: &RoundDab,
    tilt: &TiltEllipse,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    center: [f64; 2],
    color: [u8; 3],
) -> Result<(), TileError> {
    validate_buffer(pixels, width, height)?;
    let full = TileRect::new(0, 0, width, height);
    let _ = stamp_tilted_dab_clipped(dab, tilt, pixels, width, height, center, color, full)?;
    Ok(())
}

/// Stamps a [`RoundDab`] into a full canvas RGBA8 buffer, mutating only pixels
/// inside `clip`. Returns `true` if at least one pixel byte changed.
///
/// Partitioning a canvas into disjoint [`TileClip`] rectangles and calling this
/// function on each tile produces bytes bit-for-bit identical to
/// [`RoundDab::stamp`].
pub fn stamp_dab_clipped(
    dab: &RoundDab,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    center: [f64; 2],
    color: [u8; 3],
    clip: TileRect,
) -> Result<bool, TileError> {
    validate_buffer(pixels, width, height)?;
    validate_clip(clip, width, height)?;
    if !center.iter().all(|v| v.is_finite()) {
        return Err(TileError::Dab(DabError::InvalidCenter));
    }
    let radius = dab.radius();
    if radius == 0.0 || dab.opacity() == 0.0 || clip.is_empty() {
        return Ok(false);
    }
    let Some((x0, x1, y0, y1)) = clipped_box(center, radius, radius, clip) else {
        return Ok(false);
    };
    let mut changed = false;
    let chunks = pixels.as_chunks_mut::<4>().0;
    for py in y0..y1 {
        let row_offset = py * width;
        for px in x0..x1 {
            let source_alpha = dab.alpha_at(px as f64 - center[0], py as f64 - center[1]);
            if blend_straight_rgba(&mut chunks[row_offset + px], source_alpha, color) {
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Stamps a [`RoundDab`] into a standalone tile buffer whose top-left sits at
/// `(clip.x, clip.y)` in canvas coordinates and whose dimensions are
/// `clip.width × clip.height` (tightly packed RGBA8).
pub fn stamp_dab_into_tile(
    dab: &RoundDab,
    tile_pixels: &mut [u8],
    clip: TileRect,
    center: [f64; 2],
    color: [u8; 3],
) -> Result<bool, TileError> {
    if clip.right().is_none() || clip.bottom().is_none() {
        return Err(TileError::InvalidClip);
    }
    if clip.rgba_len() != Some(tile_pixels.len()) {
        return Err(TileError::Dab(DabError::InvalidBuffer));
    }
    if !center.iter().all(|v| v.is_finite()) {
        return Err(TileError::Dab(DabError::InvalidCenter));
    }
    let radius = dab.radius();
    if radius == 0.0 || dab.opacity() == 0.0 || clip.is_empty() {
        return Ok(false);
    }
    let Some((x0, x1, y0, y1)) = clipped_box(center, radius, radius, clip) else {
        return Ok(false);
    };
    let mut changed = false;
    let chunks = tile_pixels.as_chunks_mut::<4>().0;
    for py in y0..y1 {
        let row_offset = (py - clip.y) * clip.width;
        for px in x0..x1 {
            let source_alpha = dab.alpha_at(px as f64 - center[0], py as f64 - center[1]);
            if blend_straight_rgba(&mut chunks[row_offset + (px - clip.x)], source_alpha, color) {
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Stamps a tilted elliptical dab into a full canvas RGBA8 buffer, mutating
/// only pixels inside `clip`. Returns `true` if any pixel byte changed.
#[allow(clippy::too_many_arguments)]
pub fn stamp_tilted_dab_clipped(
    dab: &RoundDab,
    tilt: &TiltEllipse,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    center: [f64; 2],
    color: [u8; 3],
    clip: TileRect,
) -> Result<bool, TileError> {
    validate_tilt(tilt)?;
    validate_buffer(pixels, width, height)?;
    validate_clip(clip, width, height)?;
    if !center.iter().all(|v| v.is_finite()) {
        return Err(TileError::Dab(DabError::InvalidCenter));
    }
    if dab.radius() == 0.0 || dab.opacity() == 0.0 || tilt.minor_axis == 0.0 || clip.is_empty() {
        return Ok(false);
    }
    let (rx, ry) = tilted_half_extents(dab, tilt);
    let Some((x0, x1, y0, y1)) = clipped_box(center, rx, ry, clip) else {
        return Ok(false);
    };
    let mut changed = false;
    let chunks = pixels.as_chunks_mut::<4>().0;
    for py in y0..y1 {
        let row_offset = py * width;
        for px in x0..x1 {
            let source_alpha =
                tilted_alpha_unchecked(dab, tilt, px as f64 - center[0], py as f64 - center[1]);
            if blend_straight_rgba(&mut chunks[row_offset + px], source_alpha, color) {
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Stamps a tilted elliptical dab into a standalone tile RGBA8 buffer covering `clip`.
pub fn stamp_tilted_dab_into_tile(
    dab: &RoundDab,
    tilt: &TiltEllipse,
    tile_pixels: &mut [u8],
    clip: TileRect,
    center: [f64; 2],
    color: [u8; 3],
) -> Result<bool, TileError> {
    validate_tilt(tilt)?;
    if clip.right().is_none() || clip.bottom().is_none() {
        return Err(TileError::InvalidClip);
    }
    if clip.rgba_len() != Some(tile_pixels.len()) {
        return Err(TileError::Dab(DabError::InvalidBuffer));
    }
    if !center.iter().all(|v| v.is_finite()) {
        return Err(TileError::Dab(DabError::InvalidCenter));
    }
    if dab.radius() == 0.0 || dab.opacity() == 0.0 || tilt.minor_axis == 0.0 || clip.is_empty() {
        return Ok(false);
    }
    let (rx, ry) = tilted_half_extents(dab, tilt);
    let Some((x0, x1, y0, y1)) = clipped_box(center, rx, ry, clip) else {
        return Ok(false);
    };
    let mut changed = false;
    let chunks = tile_pixels.as_chunks_mut::<4>().0;
    for py in y0..y1 {
        let row_offset = (py - clip.y) * clip.width;
        for px in x0..x1 {
            let source_alpha =
                tilted_alpha_unchecked(dab, tilt, px as f64 - center[0], py as f64 - center[1]);
            if blend_straight_rgba(&mut chunks[row_offset + (px - clip.x)], source_alpha, color) {
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Runs a smudge stroke clipped to `clip` on a flat RGBA8 buffer.
///
/// Pixels outside `clip` are never read or written. When `clip` covers the full
/// canvas `(0, 0, width, height)`, the result is bit-for-bit identical to
/// [`crate::smudge::smudge_stroke`].
pub fn smudge_stroke_clipped(
    dab: &RoundDab,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    centers: &[[usize; 2]],
    clip: TileRect,
) -> Result<[i64; 4], TileError> {
    validate_buffer(pixels, width, height)?;
    validate_clip(clip, width, height)?;
    let (first, rest) = centers
        .split_first()
        .ok_or(TileError::Dab(DabError::InvalidCenter))?;
    for &center in centers {
        if center[0] >= width || center[1] >= height {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
    }
    let mut held = [0i64; 4];
    let mut weight = 0.0;
    for (x, y, coverage) in smudge_footprint(dab, *first, clip) {
        let at = (y * width + x) * 4;
        let amount = MIX * f64::from(coverage) / 255.0;
        weight += amount;
        for (channel, total) in held.iter_mut().enumerate() {
            let lift = (f64::from(pixels[at + channel]) * amount).round() as u8;
            pixels[at + channel] -= lift;
            *total += i64::from(lift);
        }
    }
    let mut last = *first;
    for &center in rest {
        last = center;
        if weight == 0.0 {
            continue;
        }
        let cells = smudge_footprint(dab, center, clip);
        let load: [f64; 4] = std::array::from_fn(|c| held[c] as f64 / weight);
        for (x, y, coverage) in cells {
            let at = (y * width + x) * 4;
            let amount = MIX * f64::from(coverage) / 255.0;
            for (channel, colour) in load.iter().enumerate() {
                let p = f64::from(pixels[at + channel]);
                let next = (p + amount * (colour - p)).round().clamp(0.0, 255.0) as u8;
                held[channel] += i64::from(pixels[at + channel]) - i64::from(next);
                pixels[at + channel] = next;
            }
        }
    }
    let cells = smudge_footprint(dab, last, clip);
    let n = cells.len() as i64;
    if n == 0 {
        return Ok(held);
    }
    for channel in 0..4 {
        let share = held[channel] / n;
        let extra = held[channel] % n;
        for (k, &(x, y, _)) in cells.iter().enumerate() {
            let at = (y * width + x) * 4;
            let bonus = if (k as i64) < extra.abs() {
                extra.signum()
            } else {
                0
            };
            let old = i64::from(pixels[at + channel]);
            let new = (old + share + bonus).clamp(0, 255);
            pixels[at + channel] = new as u8;
            held[channel] -= new - old;
        }
    }
    if let (Some(right), Some(bottom)) = (clip.right(), clip.bottom()) {
        for channel in 0..4 {
            if held[channel] == 0 {
                continue;
            }
            'overflow: for y in clip.y..bottom {
                for x in clip.x..right {
                    if held[channel] == 0 {
                        break 'overflow;
                    }
                    let at = (y * width + x) * 4;
                    let old = i64::from(pixels[at + channel]);
                    let new = (old + held[channel]).clamp(0, 255);
                    pixels[at + channel] = new as u8;
                    held[channel] -= new - old;
                }
            }
        }
    }
    Ok(held)
}

/// An in-progress smudge stroke over a [`TiledCanvas`].
#[derive(Clone, Debug)]
pub struct TiledSmudgeStroke {
    weight: f64,
    held: [i64; 4],
    last: [usize; 2],
}

impl TiledSmudgeStroke {
    /// Paint carried in the smudge load per channel.
    pub const fn held(&self) -> [i64; 4] {
        self.held
    }

    pub const fn last_center(&self) -> [usize; 2] {
        self.last
    }
}

/// Sparse tile-backed RGBA8 canvas with integrated dirty-tile tracking.
///
/// Unpainted tiles are omitted from memory and treated as transparent `[0, 0, 0, 0]`.
/// Stamping dabs, tilted dabs, and smudge strokes into a [`TiledCanvas`] matches
/// full-canvas [`RoundDab::stamp`], [`stamp_tilted`], and
/// [`crate::smudge::smudge_stroke`] bit-for-bit when flattened via [`Self::to_rgba`].
#[derive(Clone, Debug)]
pub struct TiledCanvas {
    width: usize,
    height: usize,
    tile_size: usize,
    tiles: BTreeMap<TileCoord, Vec<u8>>,
    dirty: DirtyTiles,
}

impl TiledCanvas {
    pub fn new(width: usize, height: usize, tile_size: usize) -> Result<Self, TileError> {
        let dirty = DirtyTiles::new(width, height, tile_size)?;
        Ok(Self {
            width,
            height,
            tile_size,
            tiles: BTreeMap::new(),
            dirty,
        })
    }

    /// Splits a tightly packed RGBA8 buffer into sparse tiles (all-zero tiles are not stored).
    pub fn from_rgba(
        pixels: &[u8],
        width: usize,
        height: usize,
        tile_size: usize,
    ) -> Result<Self, TileError> {
        validate_grid(width, height, tile_size)?;
        validate_buffer(pixels, width, height)?;
        let mut canvas = Self::new(width, height, tile_size)?;
        let grid_w = canvas.grid_width();
        let grid_h = canvas.grid_height();
        for ty in 0..grid_h {
            for tx in 0..grid_w {
                let coord = TileCoord::new(tx, ty);
                let rect = coord.pixel_rect(tile_size, width, height)?;
                let mut tile = vec![0u8; rect.width * rect.height * 4];
                let mut non_zero = false;
                for row in 0..rect.height {
                    let src_start = ((rect.y + row) * width + rect.x) * 4;
                    let src_end = src_start + rect.width * 4;
                    let dst_start = row * rect.width * 4;
                    let src = &pixels[src_start..src_end];
                    if !non_zero && src.iter().any(|&b| b != 0) {
                        non_zero = true;
                    }
                    tile[dst_start..dst_start + rect.width * 4].copy_from_slice(src);
                }
                if non_zero {
                    canvas.tiles.insert(coord, tile);
                }
            }
        }
        Ok(canvas)
    }

    /// Flattens the tiled canvas into a tightly packed RGBA8 buffer (`width * height * 4`).
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.width * self.height * 4];
        for (&coord, tile) in &self.tiles {
            let x = coord.x * self.tile_size;
            let y = coord.y * self.tile_size;
            let tw = self.tile_size.min(self.width - x);
            let th = self.tile_size.min(self.height - y);
            for row in 0..th {
                let src_start = row * tw * 4;
                let dst_start = ((y + row) * self.width + x) * 4;
                out[dst_start..dst_start + tw * 4]
                    .copy_from_slice(&tile[src_start..src_start + tw * 4]);
            }
        }
        out
    }

    pub const fn width(&self) -> usize {
        self.width
    }

    pub const fn height(&self) -> usize {
        self.height
    }

    pub const fn tile_size(&self) -> usize {
        self.tile_size
    }

    pub const fn grid_width(&self) -> usize {
        self.width.div_ceil(self.tile_size)
    }

    pub const fn grid_height(&self) -> usize {
        self.height.div_ceil(self.tile_size)
    }

    pub fn allocated_tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn tile_rect(&self, coord: TileCoord) -> Result<TileRect, TileError> {
        coord.pixel_rect(self.tile_size, self.width, self.height)
    }

    pub fn tile_pixels(&self, coord: TileCoord) -> Option<&[u8]> {
        self.tiles.get(&coord).map(Vec::as_slice)
    }

    pub fn pixel(&self, x: usize, y: usize) -> Result<[u8; 4], TileError> {
        if x >= self.width || y >= self.height {
            return Err(TileError::InvalidClip);
        }
        Ok(self.pixel_unchecked(x, y))
    }

    pub fn set_pixel(&mut self, x: usize, y: usize, rgba: [u8; 4]) -> Result<(), TileError> {
        if x >= self.width || y >= self.height {
            return Err(TileError::InvalidClip);
        }
        let old = self.pixel_unchecked(x, y);
        if old == rgba {
            return Ok(());
        }
        let coord = TileCoord::new(x / self.tile_size, y / self.tile_size);
        let rect = self.tile_rect_unchecked(coord);
        let tile = self
            .tiles
            .entry(coord)
            .or_insert_with(|| vec![0u8; rect.width * rect.height * 4]);
        let idx = ((y - rect.y) * rect.width + (x - rect.x)) * 4;
        tile[idx..idx + 4].copy_from_slice(&rgba);
        let _ = self.dirty.mark_tile(coord);
        Ok(())
    }

    pub fn dirty_tiles(&self) -> &DirtyTiles {
        &self.dirty
    }

    pub fn take_dirty_tiles(&mut self) -> Vec<TileCoord> {
        self.dirty.take()
    }

    pub fn clear_dirty_tiles(&mut self) {
        self.dirty.clear();
    }

    /// Stamps a [`RoundDab`] into only the affected tiles, updating dirty-tile tracking.
    /// Returns the tile coordinates modified by this dab.
    pub fn stamp_dab(
        &mut self,
        dab: &RoundDab,
        center: [f64; 2],
        color: [u8; 3],
    ) -> Result<Vec<TileCoord>, TileError> {
        if !center.iter().all(|v| v.is_finite()) {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        let radius = dab.radius();
        if radius == 0.0 || dab.opacity() == 0.0 {
            return Ok(Vec::new());
        }
        let full = TileRect::new(0, 0, self.width, self.height);
        let Some((x0, x1, y0, y1)) = clipped_box(center, radius, radius, full) else {
            return Ok(Vec::new());
        };
        let tx0 = x0 / self.tile_size;
        let tx1 = (x1 - 1) / self.tile_size;
        let ty0 = y0 / self.tile_size;
        let ty1 = (y1 - 1) / self.tile_size;
        let mut touched = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let coord = TileCoord::new(tx, ty);
                let rect = self.tile_rect_unchecked(coord);
                let changed = if let Some(tile) = self.tiles.get_mut(&coord) {
                    stamp_dab_into_tile(dab, tile, rect, center, color)?
                } else {
                    let mut scratch = vec![0u8; rect.width * rect.height * 4];
                    let changed = stamp_dab_into_tile(dab, &mut scratch, rect, center, color)?;
                    if changed {
                        self.tiles.insert(coord, scratch);
                    }
                    changed
                };
                if changed {
                    let _ = self.dirty.mark_tile(coord);
                    touched.push(coord);
                }
            }
        }
        Ok(touched)
    }

    /// Stamps a tilted elliptical dab into only the affected tiles, updating dirty-tile tracking.
    pub fn stamp_tilted_dab(
        &mut self,
        dab: &RoundDab,
        tilt: &TiltEllipse,
        center: [f64; 2],
        color: [u8; 3],
    ) -> Result<Vec<TileCoord>, TileError> {
        validate_tilt(tilt)?;
        if !center.iter().all(|v| v.is_finite()) {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        if dab.radius() == 0.0 || dab.opacity() == 0.0 || tilt.minor_axis == 0.0 {
            return Ok(Vec::new());
        }
        let (rx, ry) = tilted_half_extents(dab, tilt);
        let full = TileRect::new(0, 0, self.width, self.height);
        let Some((x0, x1, y0, y1)) = clipped_box(center, rx, ry, full) else {
            return Ok(Vec::new());
        };
        let tx0 = x0 / self.tile_size;
        let tx1 = (x1 - 1) / self.tile_size;
        let ty0 = y0 / self.tile_size;
        let ty1 = (y1 - 1) / self.tile_size;
        let mut touched = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let coord = TileCoord::new(tx, ty);
                let rect = self.tile_rect_unchecked(coord);
                let changed = if let Some(tile) = self.tiles.get_mut(&coord) {
                    stamp_tilted_dab_into_tile(dab, tilt, tile, rect, center, color)?
                } else {
                    let mut scratch = vec![0u8; rect.width * rect.height * 4];
                    let changed =
                        stamp_tilted_dab_into_tile(dab, tilt, &mut scratch, rect, center, color)?;
                    if changed {
                        self.tiles.insert(coord, scratch);
                    }
                    changed
                };
                if changed {
                    let _ = self.dirty.mark_tile(coord);
                    touched.push(coord);
                }
            }
        }
        Ok(touched)
    }

    /// Starts a smudge stroke on this tiled canvas, lifting paint under `center`.
    pub fn begin_smudge(
        &mut self,
        dab: &RoundDab,
        center: [usize; 2],
    ) -> Result<TiledSmudgeStroke, TileError> {
        if center[0] >= self.width || center[1] >= self.height {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        let full = TileRect::new(0, 0, self.width, self.height);
        let mut held = [0i64; 4];
        let mut weight = 0.0;
        for (x, y, coverage) in smudge_footprint(dab, center, full) {
            let amount = MIX * f64::from(coverage) / 255.0;
            weight += amount;
            let mut pixel = self.pixel_unchecked(x, y);
            let old = pixel;
            for (channel, total) in held.iter_mut().enumerate() {
                let lift = (f64::from(pixel[channel]) * amount).round() as u8;
                pixel[channel] -= lift;
                *total += i64::from(lift);
            }
            if pixel != old {
                self.write_pixel_unchecked(x, y, pixel);
            }
        }
        Ok(TiledSmudgeStroke {
            weight,
            held,
            last: center,
        })
    }

    /// Exchanges paint between the tiled canvas under `center` and `stroke`'s load.
    pub fn smudge_dab(
        &mut self,
        stroke: &mut TiledSmudgeStroke,
        dab: &RoundDab,
        center: [usize; 2],
    ) -> Result<Vec<TileCoord>, TileError> {
        if center[0] >= self.width || center[1] >= self.height {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        let full = TileRect::new(0, 0, self.width, self.height);
        let cells = smudge_footprint(dab, center, full);
        stroke.last = center;
        if stroke.weight == 0.0 {
            return Ok(Vec::new());
        }
        let load: [f64; 4] = std::array::from_fn(|c| stroke.held[c] as f64 / stroke.weight);
        let mut touched = BTreeSet::new();
        for (x, y, coverage) in cells {
            let amount = MIX * f64::from(coverage) / 255.0;
            let mut pixel = self.pixel_unchecked(x, y);
            let old = pixel;
            for (channel, colour) in load.iter().enumerate() {
                let p = f64::from(pixel[channel]);
                let next = (p + amount * (colour - p)).round().clamp(0.0, 255.0) as u8;
                stroke.held[channel] += i64::from(pixel[channel]) - i64::from(next);
                pixel[channel] = next;
            }
            if pixel != old {
                let coord = self.write_pixel_unchecked(x, y, pixel);
                touched.insert(coord);
            }
        }
        Ok(touched.into_iter().collect())
    }

    /// Finishes `stroke`, depositing its remaining load evenly under the last dab
    /// (and overflowing across the canvas in row-major order only if saturated).
    pub fn finish_smudge(
        &mut self,
        mut stroke: TiledSmudgeStroke,
        dab: &RoundDab,
    ) -> Result<[i64; 4], TileError> {
        if stroke.last[0] >= self.width || stroke.last[1] >= self.height {
            return Err(TileError::Dab(DabError::InvalidCenter));
        }
        let full = TileRect::new(0, 0, self.width, self.height);
        let cells = smudge_footprint(dab, stroke.last, full);
        let n = cells.len() as i64;
        if n == 0 {
            return Ok(stroke.held);
        }
        for channel in 0..4 {
            let share = stroke.held[channel] / n;
            let extra = stroke.held[channel] % n;
            for (k, &(x, y, _)) in cells.iter().enumerate() {
                let bonus = if (k as i64) < extra.abs() {
                    extra.signum()
                } else {
                    0
                };
                let mut pixel = self.pixel_unchecked(x, y);
                let old = i64::from(pixel[channel]);
                let new = (old + share + bonus).clamp(0, 255);
                if new != old {
                    pixel[channel] = new as u8;
                    self.write_pixel_unchecked(x, y, pixel);
                }
                stroke.held[channel] -= new - old;
            }
        }
        for channel in 0..4 {
            if stroke.held[channel] == 0 {
                continue;
            }
            'overflow: for y in 0..self.height {
                for x in 0..self.width {
                    if stroke.held[channel] == 0 {
                        break 'overflow;
                    }
                    let mut pixel = self.pixel_unchecked(x, y);
                    let old = i64::from(pixel[channel]);
                    let new = (old + stroke.held[channel]).clamp(0, 255);
                    if new != old {
                        pixel[channel] = new as u8;
                        self.write_pixel_unchecked(x, y, pixel);
                    }
                    stroke.held[channel] -= new - old;
                }
            }
        }
        Ok(stroke.held)
    }

    /// Runs a complete atomic smudge stroke across `centers`.
    ///
    /// Every center is validated before any tile is modified. Flattening via
    /// [`Self::to_rgba`] produces bytes bit-for-bit identical to
    /// [`crate::smudge::smudge_stroke`].
    pub fn smudge_stroke(
        &mut self,
        dab: &RoundDab,
        centers: &[[usize; 2]],
    ) -> Result<[i64; 4], TileError> {
        let (first, rest) = centers
            .split_first()
            .ok_or(TileError::Dab(DabError::InvalidCenter))?;
        for &center in centers {
            if center[0] >= self.width || center[1] >= self.height {
                return Err(TileError::Dab(DabError::InvalidCenter));
            }
        }
        let mut stroke = self.begin_smudge(dab, *first)?;
        for &center in rest {
            let _ = self.smudge_dab(&mut stroke, dab, center)?;
        }
        self.finish_smudge(stroke, dab)
    }

    fn tile_rect_unchecked(&self, coord: TileCoord) -> TileRect {
        let x = coord.x * self.tile_size;
        let y = coord.y * self.tile_size;
        TileRect {
            x,
            y,
            width: self.tile_size.min(self.width - x),
            height: self.tile_size.min(self.height - y),
        }
    }

    fn pixel_unchecked(&self, x: usize, y: usize) -> [u8; 4] {
        let coord = TileCoord::new(x / self.tile_size, y / self.tile_size);
        let Some(tile) = self.tiles.get(&coord) else {
            return [0; 4];
        };
        let rect = self.tile_rect_unchecked(coord);
        let idx = ((y - rect.y) * rect.width + (x - rect.x)) * 4;
        [tile[idx], tile[idx + 1], tile[idx + 2], tile[idx + 3]]
    }

    fn write_pixel_unchecked(&mut self, x: usize, y: usize, rgba: [u8; 4]) -> TileCoord {
        let coord = TileCoord::new(x / self.tile_size, y / self.tile_size);
        let rect = self.tile_rect_unchecked(coord);
        let tile = self
            .tiles
            .entry(coord)
            .or_insert_with(|| vec![0u8; rect.width * rect.height * 4]);
        let idx = ((y - rect.y) * rect.width + (x - rect.x)) * 4;
        tile[idx..idx + 4].copy_from_slice(&rgba);
        let _ = self.dirty.mark_tile(coord);
        coord
    }
}

fn validate_grid(width: usize, height: usize, tile_size: usize) -> Result<(), TileError> {
    if tile_size == 0 {
        return Err(TileError::InvalidTileSize);
    }
    if width == 0
        || height == 0
        || width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .is_none()
    {
        return Err(TileError::InvalidCanvas);
    }
    Ok(())
}

fn validate_buffer(pixels: &[u8], width: usize, height: usize) -> Result<(), TileError> {
    if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(pixels.len()) {
        return Err(TileError::Dab(DabError::InvalidBuffer));
    }
    Ok(())
}

fn validate_clip(clip: TileRect, width: usize, height: usize) -> Result<(), TileError> {
    let Some(right) = clip.right() else {
        return Err(TileError::InvalidClip);
    };
    let Some(bottom) = clip.bottom() else {
        return Err(TileError::InvalidClip);
    };
    if right > width || bottom > height {
        return Err(TileError::InvalidClip);
    }
    Ok(())
}

fn validate_tilt(tilt: &TiltEllipse) -> Result<(), TileError> {
    if !tilt.major_axis.is_finite()
        || tilt.major_axis <= 0.0
        || !tilt.minor_axis.is_finite()
        || tilt.minor_axis < 0.0
        || !tilt.angle_degrees.is_finite()
    {
        return Err(TileError::InvalidTilt);
    }
    Ok(())
}

fn tilted_alpha_unchecked(dab: &RoundDab, tilt: &TiltEllipse, dx: f64, dy: f64) -> f64 {
    if tilt.major_axis == 1.0 && tilt.minor_axis == 1.0 {
        return dab.alpha_at(dx, dy);
    }
    let radius = dab.radius();
    let a = radius * f64::from(tilt.major_axis);
    let b = radius * f64::from(tilt.minor_axis);
    if a == 0.0 || b == 0.0 || !dx.is_finite() || !dy.is_finite() {
        return 0.0;
    }
    let theta = f64::from(tilt.angle_degrees).to_radians();
    let cos_t = theta.cos();
    let sin_t = theta.sin();
    let u = dx * cos_t + dy * sin_t;
    let v = -dx * sin_t + dy * cos_t;
    let normalized = (u / a).hypot(v / b);
    if !normalized.is_finite() || normalized >= 1.0 {
        return 0.0;
    }
    let coverage = if normalized <= dab.hardness() {
        1.0
    } else {
        (1.0 - normalized) / (1.0 - dab.hardness())
    };
    coverage * dab.opacity()
}

fn tilted_half_extents(dab: &RoundDab, tilt: &TiltEllipse) -> (f64, f64) {
    let radius = dab.radius();
    if tilt.major_axis == 1.0 && tilt.minor_axis == 1.0 {
        return (radius, radius);
    }
    let a = radius * f64::from(tilt.major_axis);
    let b = radius * f64::from(tilt.minor_axis);
    let theta = f64::from(tilt.angle_degrees).to_radians();
    let cos_t = theta.cos();
    let sin_t = theta.sin();
    ((a * cos_t).hypot(b * sin_t), (a * sin_t).hypot(b * cos_t))
}

fn clipped_axis_range(
    center: f64,
    half_extent: f64,
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    if start >= end {
        return None;
    }
    if !half_extent.is_finite() {
        return Some((start, end));
    }
    let lo_f = (center - half_extent).floor();
    let hi_f = (center + half_extent).ceil();
    let start_f = start as f64;
    let last_f = (end - 1) as f64;
    if hi_f < start_f || lo_f > last_f {
        return None;
    }
    let x0 = if lo_f <= start_f {
        start
    } else {
        (lo_f as usize).clamp(start, end - 1)
    };
    let x1_incl = if hi_f >= last_f {
        end - 1
    } else {
        (hi_f as usize).clamp(start, end - 1)
    };
    if x0 > x1_incl {
        None
    } else {
        Some((x0, x1_incl + 1))
    }
}

fn clipped_box(
    center: [f64; 2],
    rx: f64,
    ry: f64,
    clip: TileRect,
) -> Option<(usize, usize, usize, usize)> {
    let right = clip.right()?;
    let bottom = clip.bottom()?;
    let (x0, x1) = clipped_axis_range(center[0], rx, clip.x, right)?;
    let (y0, y1) = clipped_axis_range(center[1], ry, clip.y, bottom)?;
    Some((x0, x1, y0, y1))
}

fn blend_straight_rgba(pixel: &mut [u8; 4], source_alpha: f64, color: [u8; 3]) -> bool {
    if source_alpha == 0.0 {
        return false;
    }
    let retained_alpha = f64::from(pixel[3]) / 255.0 * (1.0 - source_alpha);
    let alpha = source_alpha + retained_alpha;
    if alpha > 0.0 {
        let previous = *pixel;
        for channel in 0..3 {
            pixel[channel] = ((f64::from(color[channel]) * source_alpha
                + f64::from(pixel[channel]) * retained_alpha)
                / alpha)
                .round() as u8;
        }
        pixel[3] = (alpha * 255.0).round() as u8;
        return *pixel != previous;
    }
    false
}

fn smudge_footprint(dab: &RoundDab, center: [usize; 2], clip: TileRect) -> Vec<(usize, usize, u8)> {
    let radius = dab.radius();
    if radius == 0.0 || dab.opacity() == 0.0 || clip.is_empty() {
        return Vec::new();
    }
    let cx = center[0] as f64;
    let cy = center[1] as f64;
    let Some((x0, x1, y0, y1)) = clipped_box([cx, cy], radius, radius, clip) else {
        return Vec::new();
    };
    let mut cells = Vec::new();
    for py in y0..y1 {
        for px in x0..x1 {
            let source_alpha = dab.alpha_at(px as f64 - cx, py as f64 - cy);
            if source_alpha == 0.0 {
                continue;
            }
            let coverage = (source_alpha * 255.0).round() as u8;
            if coverage > 0 {
                cells.push((px, py, coverage));
            }
        }
    }
    cells
}
