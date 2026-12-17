//! Hard lines, pressure/tilt strokes, stabilized strokes, and smudge painting on sparse tiles.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use brush_engine::dab::{DabError, RoundDab};
use brush_engine::pressure::{DynamicsError, PressureCurve, TiltEllipse};
use brush_engine::smudge::smudge_stroke;
use brush_engine::stabilizer::{Point, Stabilizer};
use brush_engine::tiles::{DirtyTiles, TileError as BrushTileError, TileRect};

use crate::blend::source_over;
use crate::layer::{Document, Layer};
use crate::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileError, TileStore};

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
    InvalidTilt,
    InvalidRotation,
    InvalidDiameter,
    InvalidOpacity,
    InvalidStabilizer,
    InvalidSmudge,
    InvalidClip,
}

impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLayer => f.write_str("layer index out of range"),
            Self::EmptyStroke => f.write_str("stroke must contain at least one sample"),
            Self::InvalidCenter => {
                f.write_str("dab center must be finite and within canvas bounds")
            }
            Self::InvalidPressure => f.write_str("pressure must be finite and in [0, 1]"),
            Self::InvalidHardness => f.write_str("hardness must be finite and in [0, 1]"),
            Self::InvalidPixel(error) => write!(f, "invalid pixel: {error}"),
            Self::HistoryLimit => f.write_str("stroke exceeds undo history tile capacity"),
            Self::InvalidTilt => f.write_str("tilt vector must be finite with magnitude <= 90 deg"),
            Self::InvalidRotation => f.write_str("rotation must be finite and in [0, 359] deg"),
            Self::InvalidDiameter => f.write_str("brush diameter or scale must be finite and > 0"),
            Self::InvalidOpacity => f.write_str("opacity must be finite and in [0, 1]"),
            Self::InvalidStabilizer => f.write_str("stabilizer rejected sample coordinates"),
            Self::InvalidSmudge => f.write_str("smudge stroke failed validation"),
            Self::InvalidClip => f.write_str("clip rectangle is out of canvas bounds or overflows"),
        }
    }
}

impl std::error::Error for PaintError {}

/// A stylus sample with pressure, tilt, and barrel rotation in document pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StylusDab {
    pub center: [f64; 2],
    pub pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub rotation: f32,
}

impl StylusDab {
    pub fn new(center: [f64; 2], pressure: f32, tilt_x: f32, tilt_y: f32, rotation: f32) -> Self {
        Self {
            center,
            pressure,
            tilt_x,
            tilt_y,
            rotation,
        }
    }

    pub fn from_pressure(dab: PressureDab) -> Self {
        Self {
            center: dab.center,
            pressure: dab.pressure,
            tilt_x: 0.0,
            tilt_y: 0.0,
            rotation: 0.0,
        }
    }
}

/// Brush configuration for pressure + tilt + optional stabilization strokes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrushOptions {
    /// Positive multiplier applied to the `PressureCurve` diameter.
    pub size_scale: f64,
    /// Dab hardness in `[0, 1]`.
    pub hardness: f64,
    /// Multiplier applied to the `PressureCurve` opacity, in `[0, 1]`.
    pub opacity_scale: f64,
    /// Smooth sample centers with `brush_engine::stabilizer::Stabilizer` and flush the exact endpoint.
    pub stabilize: bool,
}

impl Default for BrushOptions {
    fn default() -> Self {
        Self {
            size_scale: 1.0,
            hardness: 0.8,
            opacity_scale: 1.0,
            stabilize: false,
        }
    }
}

impl BrushOptions {
    pub fn new(hardness: f64) -> Self {
        Self {
            hardness,
            ..Self::default()
        }
    }

    fn validate(self) -> Result<(), PaintError> {
        if !self.size_scale.is_finite() || self.size_scale <= 0.0 {
            return Err(PaintError::InvalidDiameter);
        }
        if !self.hardness.is_finite() || !(0.0..=1.0).contains(&self.hardness) {
            return Err(PaintError::InvalidHardness);
        }
        if !self.opacity_scale.is_finite() || !(0.0..=1.0).contains(&self.opacity_scale) {
            return Err(PaintError::InvalidOpacity);
        }
        Ok(())
    }
}

/// Validated elliptical dab derived from pressure and `brush_engine::pressure::TiltEllipse`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TiltDab {
    diameter: f64,
    hardness: f64,
    opacity: f64,
    tilt: TiltEllipse,
}

impl TiltDab {
    pub fn new(
        diameter: f64,
        hardness: f64,
        opacity: f64,
        tilt: TiltEllipse,
    ) -> Result<Self, PaintError> {
        if !diameter.is_finite() || diameter <= 0.0 {
            return Err(PaintError::InvalidDiameter);
        }
        if !hardness.is_finite() || !(0.0..=1.0).contains(&hardness) {
            return Err(PaintError::InvalidHardness);
        }
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(PaintError::InvalidOpacity);
        }
        if !tilt.major_axis.is_finite()
            || tilt.major_axis <= 0.0
            || !tilt.minor_axis.is_finite()
            || !(0.0..=tilt.major_axis).contains(&tilt.minor_axis)
            || !tilt.angle_degrees.is_finite()
        {
            return Err(PaintError::InvalidTilt);
        }
        Ok(Self {
            diameter,
            hardness,
            opacity,
            tilt,
        })
    }

    pub fn from_stylus(sample: StylusDab, options: BrushOptions) -> Result<Self, PaintError> {
        options.validate()?;
        let response = PressureCurve
            .sample(sample.pressure)
            .map_err(|_| PaintError::InvalidPressure)?;
        let tilt = TiltEllipse::from_degrees(sample.tilt_x, sample.tilt_y, sample.rotation)
            .map_err(|error| match error {
                DynamicsError::InvalidPressure => PaintError::InvalidPressure,
                DynamicsError::InvalidTilt => PaintError::InvalidTilt,
                DynamicsError::InvalidRotation => PaintError::InvalidRotation,
            })?;
        let diameter = f64::from(response.size) * options.size_scale;
        let opacity = f64::from(response.opacity) * options.opacity_scale;
        Self::new(diameter, options.hardness, opacity, tilt)
    }

    pub fn diameter(&self) -> f64 {
        self.diameter
    }

    pub fn hardness(&self) -> f64 {
        self.hardness
    }

    pub fn opacity(&self) -> f64 {
        self.opacity
    }

    pub fn tilt(&self) -> TiltEllipse {
        self.tilt
    }

    /// Tight axis-aligned half-extents `(half_x, half_y)` of the rotated ellipse.
    pub fn half_extents(&self) -> (f64, f64) {
        let rx = (self.diameter * f64::from(self.tilt.major_axis)) * 0.5;
        let ry = (self.diameter * f64::from(self.tilt.minor_axis)) * 0.5;
        if self.tilt.major_axis == self.tilt.minor_axis {
            return (rx, ry);
        }
        let (sin_a, cos_a) = f64::from(self.tilt.angle_degrees).to_radians().sin_cos();
        let half_x = (rx * cos_a).hypot(ry * sin_a);
        let half_y = (rx * sin_a).hypot(ry * cos_a);
        (half_x, half_y)
    }

    /// Source alpha at pixel displacement `(dx, dy)` from the dab center.
    /// Matches `RoundDab::alpha_at` when `tilt` is circular (`major_axis == minor_axis`).
    pub fn alpha_at(&self, dx: f64, dy: f64) -> f64 {
        if self.opacity == 0.0 || !dx.is_finite() || !dy.is_finite() {
            return 0.0;
        }
        let rx = (self.diameter * f64::from(self.tilt.major_axis)) * 0.5;
        let ry = (self.diameter * f64::from(self.tilt.minor_axis)) * 0.5;
        if !rx.is_finite() || rx <= 0.0 {
            return 0.0;
        }
        let normalized = if self.tilt.major_axis == self.tilt.minor_axis {
            dx.hypot(dy) / rx
        } else {
            let (sin_a, cos_a) = f64::from(self.tilt.angle_degrees).to_radians().sin_cos();
            let along_major = dx * cos_a + dy * sin_a;
            let along_minor = -dx * sin_a + dy * cos_a;
            if ry == 0.0 {
                if along_minor.abs() > 1e-12 {
                    return 0.0;
                }
                along_major.abs() / rx
            } else {
                (along_major / rx).hypot(along_minor / ry)
            }
        };
        if !normalized.is_finite() || normalized >= 1.0 {
            return 0.0;
        }
        let coverage = if normalized <= self.hardness {
            1.0
        } else {
            (1.0 - normalized) / (1.0 - self.hardness)
        };
        coverage * self.opacity
    }
}

/// Interactive stroke stabilizer wrapping `brush_engine::stabilizer::Stabilizer`.
/// Call [`Self::finish`] on pen-up to flush the exact raw stroke endpoint.
#[derive(Clone, Debug, Default)]
pub struct StrokeStabilizer {
    inner: Stabilizer,
    last_sample: Option<StylusDab>,
}

impl StrokeStabilizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, sample: StylusDab) -> Result<StylusDab, PaintError> {
        let stabilized = self
            .inner
            .push(Point {
                x: sample.center[0],
                y: sample.center[1],
            })
            .map_err(|_| PaintError::InvalidStabilizer)?;
        self.last_sample = Some(sample);
        Ok(StylusDab {
            center: [stabilized.x, stabilized.y],
            ..sample
        })
    }

    /// Flushes the exact raw endpoint via `Stabilizer::pen_up` and resets state.
    pub fn finish(&mut self) -> Option<StylusDab> {
        let endpoint = self.inner.pen_up()?;
        let last = self.last_sample.take()?;
        Some(StylusDab {
            center: [endpoint.x, endpoint.y],
            ..last
        })
    }

    pub fn reset(&mut self) {
        let _ = self.inner.pen_up();
        self.last_sample = None;
    }
}

/// Stabilize a point sequence with `brush_engine::stabilizer::Stabilizer` and
/// flush the exact raw endpoint via `pen_up()`.
pub fn stabilize_points(points: &[[f64; 2]]) -> Result<Vec<[f64; 2]>, PaintError> {
    if points.is_empty() {
        return Err(PaintError::EmptyStroke);
    }
    let mut stabilizer = Stabilizer::new();
    let mut out = Vec::with_capacity(points.len() + 1);
    for &[x, y] in points {
        let p = stabilizer
            .push(Point { x, y })
            .map_err(|_| PaintError::InvalidStabilizer)?;
        out.push([p.x, p.y]);
    }
    if let Some(end) = stabilizer.pen_up() {
        let target = [end.x, end.y];
        match out.last_mut() {
            Some(last) if (last[0] - target[0]).hypot(last[1] - target[1]) <= 1e-9 => {
                *last = target;
            }
            _ => out.push(target),
        }
    }
    Ok(out)
}

/// Stabilize a sequence of stylus samples and flush the exact raw endpoint.
pub fn stabilize_stylus_dabs(dabs: &[StylusDab]) -> Result<Vec<StylusDab>, PaintError> {
    if dabs.is_empty() {
        return Err(PaintError::EmptyStroke);
    }
    let mut stabilizer = StrokeStabilizer::new();
    let mut out = Vec::with_capacity(dabs.len() + 1);
    for &sample in dabs {
        out.push(stabilizer.push(sample)?);
    }
    if let Some(end) = stabilizer.finish() {
        match out.last_mut() {
            Some(last)
                if (last.center[0] - end.center[0]).hypot(last.center[1] - end.center[1])
                    <= 1e-9 =>
            {
                last.center = end.center;
            }
            _ => out.push(end),
        }
    }
    Ok(out)
}

fn pixel_bounds(center: f64, half_extent: f64, extent: u32) -> Option<(u32, u32)> {
    if extent == 0 || !center.is_finite() || !half_extent.is_finite() || half_extent < 0.0 {
        return None;
    }
    let low = (center - half_extent).ceil();
    let high = (center + half_extent).floor();
    let max_coord = f64::from(extent - 1);
    if high < 0.0 || low > max_coord {
        return None;
    }
    let min = low.max(0.0) as u32;
    let max = high.min(max_coord) as u32;
    (min <= max).then_some((min, max))
}

fn finish_premultiplied(mut out: [f32; 4]) -> [f32; 4] {
    let alpha = out[3].clamp(0.0, 1.0);
    for channel in &mut out[..3] {
        *channel = channel.clamp(0.0, alpha);
    }
    out[3] = alpha;
    out
}

fn prepare_stylus_dabs(
    width: u32,
    height: u32,
    dabs: &[StylusDab],
    colour: [f32; 4],
    options: BrushOptions,
) -> Result<Vec<(StylusDab, TiltDab)>, PaintError> {
    if width == 0 || height == 0 {
        return Err(PaintError::InvalidCenter);
    }
    if dabs.is_empty() {
        return Err(PaintError::EmptyStroke);
    }
    options.validate()?;
    Tile::default()
        .set_pixel(0, 0, colour)
        .map_err(PaintError::InvalidPixel)?;

    // Validate every raw sample atomically before stabilization or rasterization.
    for &sample in dabs {
        let [cx, cy] = sample.center;
        if !(0.0..f64::from(width)).contains(&cx) || !(0.0..f64::from(height)).contains(&cy) {
            return Err(PaintError::InvalidCenter);
        }
        let _ = TiltDab::from_stylus(sample, options)?;
    }

    let effective = if options.stabilize {
        stabilize_stylus_dabs(dabs)?
    } else {
        dabs.to_vec()
    };

    let mut prepared = Vec::with_capacity(effective.len());
    for sample in effective {
        let dab = TiltDab::from_stylus(sample, options)?;
        prepared.push((sample, dab));
    }
    Ok(prepared)
}

fn rasterize_tilt_dabs_into_map(
    store: &TileStore,
    width: u32,
    height: u32,
    prepared: &[(StylusDab, TiltDab)],
    colour: [f32; 4],
    clip: Option<TileRect>,
    capacity: Option<usize>,
) -> Result<BTreeMap<(i32, i32), Tile>, PaintError> {
    let mut tiles: BTreeMap<(i32, i32), Tile> = BTreeMap::new();
    let clip_bounds = match clip {
        Some(rect) => {
            let right = rect.right().ok_or(PaintError::InvalidClip)?;
            let bottom = rect.bottom().ok_or(PaintError::InvalidClip)?;
            if right > width as usize || bottom > height as usize {
                return Err(PaintError::InvalidClip);
            }
            if rect.is_empty() {
                return Ok(tiles);
            }
            Some((
                rect.x as u32,
                (right - 1) as u32,
                rect.y as u32,
                (bottom - 1) as u32,
            ))
        }
        None => None,
    };
    if colour[3] == 0.0 {
        return Ok(tiles);
    }
    let side = TILE_SIZE as u32;
    for &(sample, dab) in prepared {
        if dab.opacity() == 0.0 {
            continue;
        }
        let [cx, cy] = sample.center;
        let (half_x, half_y) = dab.half_extents();
        let Some((mut x0, mut x1)) = pixel_bounds(cx, half_x, width) else {
            continue;
        };
        let Some((mut y0, mut y1)) = pixel_bounds(cy, half_y, height) else {
            continue;
        };
        if let Some((cx0, cx1, cy0, cy1)) = clip_bounds {
            x0 = x0.max(cx0);
            x1 = x1.min(cx1);
            y0 = y0.max(cy0);
            y1 = y1.min(cy1);
            if x0 > x1 || y0 > y1 {
                continue;
            }
        }
        for ty in y0 / side..=y1 / side {
            for tx in x0 / side..=x1 / side {
                let key = (tx as i32, ty as i32);
                let pending = tiles.remove(&key);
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
                        let next = finish_premultiplied(source_over(
                            old,
                            colour.map(|channel| channel * alpha),
                        ));
                        if old != next {
                            if capacity.is_some_and(|cap| tiles.len() >= cap) {
                                return Err(PaintError::HistoryLimit);
                            }
                            tile.set_pixel(u, v, next)
                                .map_err(PaintError::InvalidPixel)?;
                            changed = true;
                        }
                    }
                }
                if changed {
                    tiles.insert(key, tile);
                }
            }
        }
    }
    Ok(tiles)
}

#[derive(Clone, Copy)]
struct SmudgeParams {
    diameter: f64,
    hardness: f64,
    opacity: f64,
    stabilize: bool,
}

fn smudge_into_map(
    store: &TileStore,
    width: u32,
    height: u32,
    centers: &[[f64; 2]],
    params: SmudgeParams,
    capacity: Option<usize>,
) -> Result<BTreeMap<(i32, i32), Tile>, PaintError> {
    if width == 0 || height == 0 {
        return Err(PaintError::InvalidCenter);
    }
    if centers.is_empty() {
        return Err(PaintError::EmptyStroke);
    }
    let dab =
        RoundDab::new(params.diameter, 1.0, params.hardness, params.opacity).map_err(|error| {
            match error {
                DabError::InvalidDiameter => PaintError::InvalidDiameter,
                DabError::InvalidPressure => PaintError::InvalidPressure,
                DabError::InvalidHardness => PaintError::InvalidHardness,
                DabError::InvalidOpacity => PaintError::InvalidOpacity,
                DabError::InvalidCenter => PaintError::InvalidCenter,
                DabError::InvalidBuffer => PaintError::InvalidSmudge,
            }
        })?;
    for &[cx, cy] in centers {
        if !(0.0..f64::from(width)).contains(&cx) || !(0.0..f64::from(height)).contains(&cy) {
            return Err(PaintError::InvalidCenter);
        }
    }
    let effective = if params.stabilize {
        stabilize_points(centers)?
    } else {
        centers.to_vec()
    };
    if params.opacity == 0.0 {
        return Ok(BTreeMap::new());
    }

    let max_x_bound = i64::from(width - 1);
    let max_y_bound = i64::from(height - 1);
    let mut pixel_centers = Vec::with_capacity(effective.len());
    let mut min_cx = u32::MAX;
    let mut max_cx = 0u32;
    let mut min_cy = u32::MAX;
    let mut max_cy = 0u32;
    for [cx, cy] in effective {
        if !cx.is_finite() || !cy.is_finite() {
            return Err(PaintError::InvalidCenter);
        }
        let px = (cx.round() as i64).clamp(0, max_x_bound) as u32;
        let py = (cy.round() as i64).clamp(0, max_y_bound) as u32;
        min_cx = min_cx.min(px);
        max_cx = max_cx.max(px);
        min_cy = min_cy.min(py);
        max_cy = max_cy.max(py);
        pixel_centers.push([px, py]);
    }

    let pad = (params.diameter * 0.5).ceil() as i64;
    let min_x = (i64::from(min_cx) - pad).max(0) as u32;
    let max_x = (i64::from(max_cx) + pad).min(max_x_bound) as u32;
    let min_y = (i64::from(min_cy) - pad).max(0) as u32;
    let max_y = (i64::from(max_cy) + pad).min(max_y_bound) as u32;

    let roi_w = (max_x - min_x + 1) as usize;
    let roi_h = (max_y - min_y + 1) as usize;
    let byte_len = roi_w
        .checked_mul(roi_h)
        .and_then(|n| n.checked_mul(4))
        .ok_or(PaintError::InvalidSmudge)?;
    let mut initial = vec![0u8; byte_len];

    let side = TILE_SIZE as u32;
    for ty in min_y / side..=max_y / side {
        for tx in min_x / side..=max_x / side {
            let Some(tile) = store.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let left = tx * side;
            let top = ty * side;
            for y in min_y.max(top)..=max_y.min(top + (side - 1)) {
                let row = (y - min_y) as usize * roi_w;
                let v = (y - top) as usize;
                for x in min_x.max(left)..=max_x.min(left + (side - 1)) {
                    let u = (x - left) as usize;
                    let px = tile.pixel(u, v).map_err(PaintError::InvalidPixel)?;
                    let dst = (row + (x - min_x) as usize) * 4;
                    for c in 0..4 {
                        initial[dst + c] = (px[c] * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }

    let mut working = initial.clone();
    let local_centers: Vec<[usize; 2]> = pixel_centers
        .into_iter()
        .map(|[px, py]| [(px - min_x) as usize, (py - min_y) as usize])
        .collect();
    smudge_stroke(&dab, &mut working, roi_w, roi_h, &local_centers)
        .map_err(|_| PaintError::InvalidSmudge)?;

    let mut tiles: BTreeMap<(i32, i32), Tile> = BTreeMap::new();
    for ty in min_y / side..=max_y / side {
        for tx in min_x / side..=max_x / side {
            let left = tx * side;
            let top = ty * side;
            let x_start = min_x.max(left);
            let x_end = max_x.min(left + (side - 1));
            let y_start = min_y.max(top);
            let y_end = max_y.min(top + (side - 1));

            let mut any_u8_diff = false;
            'scan: for y in y_start..=y_end {
                let row = (y - min_y) as usize * roi_w;
                for x in x_start..=x_end {
                    let idx = (row + (x - min_x) as usize) * 4;
                    if working[idx..idx + 4] != initial[idx..idx + 4] {
                        any_u8_diff = true;
                        break 'scan;
                    }
                }
            }
            if !any_u8_diff {
                continue;
            }

            let key = (tx as i32, ty as i32);
            let mut tile = store.tile_at(key.0, key.1).cloned().unwrap_or_default();
            let mut changed = false;
            for y in y_start..=y_end {
                let row = (y - min_y) as usize * roi_w;
                let v = (y - top) as usize;
                for x in x_start..=x_end {
                    let idx = (row + (x - min_x) as usize) * 4;
                    if working[idx..idx + 4] == initial[idx..idx + 4] {
                        continue;
                    }
                    let u = (x - left) as usize;
                    let old = tile.pixel(u, v).map_err(PaintError::InvalidPixel)?;
                    let raw = [
                        f32::from(working[idx]) / 255.0,
                        f32::from(working[idx + 1]) / 255.0,
                        f32::from(working[idx + 2]) / 255.0,
                        f32::from(working[idx + 3]) / 255.0,
                    ];
                    let next = finish_premultiplied(raw);
                    if old != next {
                        tile.set_pixel(u, v, next)
                            .map_err(PaintError::InvalidPixel)?;
                        changed = true;
                    }
                }
            }
            if changed {
                if capacity.is_some_and(|cap| tiles.len() >= cap) {
                    return Err(PaintError::HistoryLimit);
                }
                tiles.insert(key, tile);
            }
        }
    }
    Ok(tiles)
}

/// Stamps pressure + tilt (`TiltEllipse`) dabs directly into a sparse `TileStore`,
/// optionally stabilized via `brush_engine::stabilizer::Stabilizer`.
/// Returns only tile coordinates whose stored pixels changed.
pub fn stamp_tilt_dabs(
    store: &mut TileStore,
    width: u32,
    height: u32,
    dabs: &[StylusDab],
    colour: [f32; 4],
    options: BrushOptions,
) -> Result<BTreeSet<(i32, i32)>, PaintError> {
    let prepared = prepare_stylus_dabs(width, height, dabs, colour, options)?;
    let changed =
        rasterize_tilt_dabs_into_map(store, width, height, &prepared, colour, None, None)?;
    let mut dirty = BTreeSet::new();
    for ((tx, ty), tile) in changed {
        store.write_tile(tx, ty, tile);
        dirty.insert((tx, ty));
    }
    Ok(dirty)
}

/// Stamps pressure + tilt dabs into a sparse `TileStore`, clipped to `clip`
/// in canvas pixel coordinates. Pixels outside `clip` are never modified.
/// Partitioning a canvas into disjoint `TileRect` clips produces pixels
/// bit-for-bit identical to unclipped [`stamp_tilt_dabs`].
pub fn stamp_tilt_dabs_clipped(
    store: &mut TileStore,
    width: u32,
    height: u32,
    dabs: &[StylusDab],
    colour: [f32; 4],
    options: BrushOptions,
    clip: TileRect,
) -> Result<BTreeSet<(i32, i32)>, PaintError> {
    let prepared = prepare_stylus_dabs(width, height, dabs, colour, options)?;
    let changed =
        rasterize_tilt_dabs_into_map(store, width, height, &prepared, colour, Some(clip), None)?;
    let mut dirty = BTreeSet::new();
    for ((tx, ty), tile) in changed {
        store.write_tile(tx, ty, tile);
        dirty.insert((tx, ty));
    }
    Ok(dirty)
}

/// Smudges pixels directly in a sparse `TileStore` via `brush_engine::smudge`.
/// Returns only tile coordinates whose stored pixels changed.
pub fn smudge_tiles(
    store: &mut TileStore,
    width: u32,
    height: u32,
    centers: &[[f64; 2]],
    diameter: f64,
    hardness: f64,
    opacity: f64,
) -> Result<BTreeSet<(i32, i32)>, PaintError> {
    let changed = smudge_into_map(
        store,
        width,
        height,
        centers,
        SmudgeParams {
            diameter,
            hardness,
            opacity,
            stabilize: false,
        },
        None,
    )?;
    let mut dirty = BTreeSet::new();
    for ((tx, ty), tile) in changed {
        store.write_tile(tx, ty, tile);
        dirty.insert((tx, ty));
    }
    Ok(dirty)
}

/// Re-upload these slots after a successful stroke, undo or redo. A slot
/// absent from the document after undo must be uploaded as transparent.
#[derive(Debug, PartialEq, Eq)]
pub struct PaintChange {
    pub layer: usize,
    pub tiles: BTreeSet<(i32, i32)>,
}

impl PaintChange {
    /// Marks the canvas-clamped regions of all changed raster tiles in a
    /// `brush_engine::tiles::DirtyTiles` tracker (supports any tracker `tile_size`).
    pub fn mark_dirty(&self, tracker: &mut DirtyTiles) -> Result<usize, BrushTileError> {
        let side = TILE_SIZE;
        let width = tracker.canvas_width();
        let height = tracker.canvas_height();
        let mut added = 0;
        for &(tx, ty) in &self.tiles {
            if tx < 0 || ty < 0 {
                continue;
            }
            let x = (tx as usize).saturating_mul(side);
            let y = (ty as usize).saturating_mul(side);
            if x >= width || y >= height {
                continue;
            }
            let rect = TileRect::new(x, y, side.min(width - x), side.min(height - y));
            added += tracker.mark_rect(rect)?;
        }
        Ok(added)
    }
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

    /// Appends a new layer on top of the document without invalidating existing
    /// history layer indices.
    pub fn push_layer(&mut self, layer: Layer) {
        self.document.push_layer(layer);
    }

    /// Consumes the surface and returns the underlying compositable `Document`.
    pub fn into_document(self) -> Document {
        self.document
    }

    fn commit_revision(&mut self, mut edit: Revision) -> PaintChange {
        if edit.tiles.is_empty() {
            return PaintChange {
                layer: edit.layer,
                tiles: BTreeSet::new(),
            };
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
        change
    }

    /// Stamp a sequence of pressure + tilt (`TiltEllipse`) dabs with optional
    /// `Stabilizer` smoothing and endpoint flush as one undoable edit.
    pub fn stroke_stylus(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        colour: [f32; 4],
        options: BrushOptions,
    ) -> Result<PaintChange, PaintError> {
        let store = self
            .document
            .layers()
            .get(layer)
            .ok_or(PaintError::MissingLayer)?
            .tiles();
        let width = self.document.width();
        let height = self.document.height();
        let prepared = prepare_stylus_dabs(width, height, dabs, colour, options)?;
        let tiles = rasterize_tilt_dabs_into_map(
            store,
            width,
            height,
            &prepared,
            colour,
            None,
            Some(self.capacity),
        )?;
        Ok(self.commit_revision(Revision { layer, tiles }))
    }

    /// Stamp pressure + tilt (`TiltEllipse`) dabs as one undoable edit without stabilization.
    pub fn stroke_tilt(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        colour: [f32; 4],
        hardness: f64,
    ) -> Result<PaintChange, PaintError> {
        self.stroke_stylus(layer, dabs, colour, BrushOptions::new(hardness))
    }

    /// Stamp pressure + tilt dabs stabilized through `brush_engine::stabilizer::Stabilizer`
    /// with exact pen-up endpoint flush as one undoable edit.
    pub fn stroke_stabilized(
        &mut self,
        layer: usize,
        dabs: &[StylusDab],
        colour: [f32; 4],
        hardness: f64,
    ) -> Result<PaintChange, PaintError> {
        let options = BrushOptions {
            stabilize: true,
            ..BrushOptions::new(hardness)
        };
        self.stroke_stylus(layer, dabs, colour, options)
    }

    /// Smudge pixels on a layer via `brush_engine::smudge` as one undoable edit.
    pub fn smudge(
        &mut self,
        layer: usize,
        centers: &[[f64; 2]],
        diameter: f64,
        hardness: f64,
        opacity: f64,
    ) -> Result<PaintChange, PaintError> {
        let store = self
            .document
            .layers()
            .get(layer)
            .ok_or(PaintError::MissingLayer)?
            .tiles();
        let width = self.document.width();
        let height = self.document.height();
        let tiles = smudge_into_map(
            store,
            width,
            height,
            centers,
            SmudgeParams {
                diameter,
                hardness,
                opacity,
                stabilize: false,
            },
            Some(self.capacity),
        )?;
        Ok(self.commit_revision(Revision { layer, tiles }))
    }

    /// Smudge pixels on a layer with `Stabilizer` smoothing and exact endpoint flush
    /// as one undoable edit.
    pub fn smudge_stabilized(
        &mut self,
        layer: usize,
        centers: &[[f64; 2]],
        diameter: f64,
        hardness: f64,
        opacity: f64,
    ) -> Result<PaintChange, PaintError> {
        let store = self
            .document
            .layers()
            .get(layer)
            .ok_or(PaintError::MissingLayer)?
            .tiles();
        let width = self.document.width();
        let height = self.document.height();
        let tiles = smudge_into_map(
            store,
            width,
            height,
            centers,
            SmudgeParams {
                diameter,
                hardness,
                opacity,
                stabilize: true,
            },
            Some(self.capacity),
        )?;
        Ok(self.commit_revision(Revision { layer, tiles }))
    }
}
