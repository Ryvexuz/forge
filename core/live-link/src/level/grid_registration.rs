//! In-memory ESRI ASCII Grid coordinate registration for portable [`PlayableLevel`] heightfields.
//!
//! Maps source grid coordinates `(x, y)` (cell-center space, north row first) to and from
//! portable level terrain coordinates `(x, z)` in `[-world_size / 2, +world_size / 2]`
//! (positive Z toward later/south rows), while retaining the original source grid dimensions
//! even when [`PlayableLevel`] downsamples either heightfield axis to 129 samples.
//!
//! This module performs no CRS inference and leaves `BSLEVEL 1` serialization unchanged.

use super::{
    LevelError, PlayableLevel, TerrainHeightfield, build_level_from_dem_cells, validate_safe_name,
};

const MAX_DEM_DIMENSION: usize = 2048;

/// A source landmark mapped into portable level coordinates with its sampled heightfield elevation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MappedLevelPoint {
    /// Level-space `[x, z]` coordinates in `[-world_size / 2, +world_size / 2]`.
    pub level_xz: [f64; 2],
    /// Height sampled from the portable [`TerrainHeightfield`].
    pub height: f32,
}

impl MappedLevelPoint {
    /// Returns `[x, y, z]` in `f32` matching `PlayableLevel` spawn and entity coordinates.
    pub fn position_f32(&self) -> [f32; 3] {
        [
            self.level_xz[0] as f32,
            self.height,
            self.level_xz[1] as f32,
        ]
    }
}

/// In-memory registration between an ESRI ASCII elevation grid's cell centers and a
/// portable [`PlayableLevel`] heightfield.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridRegistration {
    source_ncols: usize,
    source_nrows: usize,
    xll_center: f64,
    yll_center: f64,
    cell_size: f64,
    world_size: f32,
}

impl GridRegistration {
    /// Creates a validated registration from original source grid dimensions, lower-left
    /// cell-center coordinates, positive cell spacing, and level terrain world size.
    pub fn new(
        source_ncols: usize,
        source_nrows: usize,
        xll_center: f64,
        yll_center: f64,
        cell_size: f64,
        world_size: f32,
    ) -> Result<Self, LevelError> {
        if source_ncols < 2 || source_nrows < 2 {
            return Err(LevelError::OutOfRange(format!(
                "grid registration dimensions {source_ncols}x{source_nrows} must be at least 2x2"
            )));
        }
        if !xll_center.is_finite() {
            return Err(LevelError::NonFinite("xllcenter".into()));
        }
        if !yll_center.is_finite() {
            return Err(LevelError::NonFinite("yllcenter".into()));
        }
        if !cell_size.is_finite() {
            return Err(LevelError::NonFinite("cellsize".into()));
        }
        if cell_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "cellsize must be strictly positive".into(),
            ));
        }
        if !world_size.is_finite() {
            return Err(LevelError::NonFinite("world_size".into()));
        }
        if world_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "world_size must be finite and > 0".into(),
            ));
        }

        let span_x = (source_ncols - 1) as f64 * cell_size;
        let span_y = (source_nrows - 1) as f64 * cell_size;
        if !span_x.is_finite() || !span_y.is_finite() {
            return Err(LevelError::NonFinite("grid sample-center span".into()));
        }
        let max_x = xll_center + span_x;
        let max_y = yll_center + span_y;
        if !max_x.is_finite() || !max_y.is_finite() {
            return Err(LevelError::NonFinite("grid sample-center extent".into()));
        }
        if max_x <= xll_center || max_y <= yll_center {
            return Err(LevelError::OutOfRange(
                "grid sample-center extent must be strictly larger than origin".into(),
            ));
        }

        Ok(Self {
            source_ncols,
            source_nrows,
            xll_center,
            yll_center,
            cell_size,
            world_size,
        })
    }

    /// Creates a validated registration from lower-left cell-corner coordinates (`xllcorner`, `yllcorner`).
    pub fn from_lower_left_corner(
        source_ncols: usize,
        source_nrows: usize,
        xll_corner: f64,
        yll_corner: f64,
        cell_size: f64,
        world_size: f32,
    ) -> Result<Self, LevelError> {
        if !xll_corner.is_finite() {
            return Err(LevelError::NonFinite("xllcorner".into()));
        }
        if !yll_corner.is_finite() {
            return Err(LevelError::NonFinite("yllcorner".into()));
        }
        if !cell_size.is_finite() {
            return Err(LevelError::NonFinite("cellsize".into()));
        }
        if cell_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "cellsize must be strictly positive".into(),
            ));
        }
        let half_cell = 0.5 * cell_size;
        Self::new(
            source_ncols,
            source_nrows,
            xll_corner + half_cell,
            yll_corner + half_cell,
            cell_size,
            world_size,
        )
    }

    /// Original source grid column count before any level heightfield reduction.
    pub const fn source_ncols(&self) -> usize {
        self.source_ncols
    }

    /// Original source grid row count before any level heightfield reduction.
    pub const fn source_nrows(&self) -> usize {
        self.source_nrows
    }

    /// Source X coordinate of the lower-left (column 0) cell center.
    pub const fn xll_center(&self) -> f64 {
        self.xll_center
    }

    /// Source Y coordinate of the lower-left (southmost row) cell center.
    pub const fn yll_center(&self) -> f64 {
        self.yll_center
    }

    /// Source spacing between adjacent cell centers.
    pub const fn cell_size(&self) -> f64 {
        self.cell_size
    }

    /// Portable level world size spanned on both X and Z axes.
    pub const fn world_size(&self) -> f32 {
        self.world_size
    }

    /// Source sample-center bounding box `([min_x, min_y], [max_x, max_y])`.
    pub fn source_center_bounds(&self) -> ([f64; 2], [f64; 2]) {
        let min_x = self.xll_center;
        let min_y = self.yll_center;
        let max_x = self.xll_center + self.span_x();
        let max_y = self.yll_center + self.span_y();
        ([min_x, min_y], [max_x, max_y])
    }

    /// Source `[x, y]` coordinate of cell `(col, row)` where `col` runs west-to-east (`0..source_ncols`)
    /// and `row` runs north-to-south (`0..source_nrows`, with `row == 0` being the northmost row).
    pub fn cell_center_source_xy(&self, col: usize, row: usize) -> Result<[f64; 2], LevelError> {
        if col >= self.source_ncols || row >= self.source_nrows {
            return Err(LevelError::OutOfRange(format!(
                "cell ({col}, {row}) outside {}x{} source grid",
                self.source_ncols, self.source_nrows
            )));
        }
        let x = self.xll_center + col as f64 * self.cell_size;
        let y = self.yll_center + (self.source_nrows - 1 - row) as f64 * self.cell_size;
        Ok([x, y])
    }

    /// Maps a source `[x, y]` coordinate inside the sampled cell-center extent to normalized
    /// heightfield coordinates `[norm_x, norm_z]` in `[0.0, 1.0] x [0.0, 1.0]`.
    pub fn source_to_normalized(&self, source_xy: [f64; 2]) -> Result<[f64; 2], LevelError> {
        let [x, y] = source_xy;
        if !x.is_finite() || !y.is_finite() {
            return Err(LevelError::NonFinite("source_xy".into()));
        }
        let ([min_x, min_y], [max_x, max_y]) = self.source_center_bounds();
        if x < min_x || x > max_x || y < min_y || y > max_y {
            return Err(LevelError::OutOfRange(format!(
                "source point ({x}, {y}) outside sampled center extent [{min_x}, {max_x}] x [{min_y}, {max_y}]"
            )));
        }
        let norm_x = ((x - min_x) / self.span_x()).clamp(0.0, 1.0);
        let norm_z = ((max_y - y) / self.span_y()).clamp(0.0, 1.0);
        Ok([norm_x, norm_z])
    }

    /// Maps a source `[x, y]` coordinate inside the sampled cell-center extent to portable
    /// level `[x, z]` coordinates in `[-world_size / 2, +world_size / 2]`.
    pub fn source_to_level_xz(&self, source_xy: [f64; 2]) -> Result<[f64; 2], LevelError> {
        let [norm_x, norm_z] = self.source_to_normalized(source_xy)?;
        let world = f64::from(self.world_size);
        let half = world * 0.5;
        Ok([-half + norm_x * world, -half + norm_z * world])
    }

    /// Inverse mapping from portable level `[x, z]` in `[-world_size / 2, +world_size / 2]`
    /// back to source `[x, y]` coordinates.
    pub fn level_xz_to_source(&self, level_xz: [f64; 2]) -> Result<[f64; 2], LevelError> {
        let [norm_x, norm_z] = self.level_xz_to_normalized(level_xz)?;
        let ([min_x, _], [_, max_y]) = self.source_center_bounds();
        Ok([
            min_x + norm_x * self.span_x(),
            max_y - norm_z * self.span_y(),
        ])
    }

    /// Samples a portable [`TerrainHeightfield`] at a source `[x, y]` point.
    pub fn sample_heightfield_at_source(
        &self,
        heightfield: &TerrainHeightfield,
        source_xy: [f64; 2],
    ) -> Result<f32, LevelError> {
        let [norm_x, norm_z] = self.source_to_normalized(source_xy)?;
        sample_validated_heightfield(heightfield, norm_x, norm_z)
    }

    /// Samples a portable [`TerrainHeightfield`] at a level `[x, z]` point within terrain bounds.
    pub fn sample_heightfield_at_level_xz(
        &self,
        heightfield: &TerrainHeightfield,
        level_xz: [f64; 2],
    ) -> Result<f32, LevelError> {
        let [norm_x, norm_z] = self.level_xz_to_normalized(level_xz)?;
        sample_validated_heightfield(heightfield, norm_x, norm_z)
    }

    /// Samples a [`PlayableLevel`]'s embedded heightfield at a source `[x, y]` point.
    pub fn sample_level_height_at_source(
        &self,
        level: &PlayableLevel,
        source_xy: [f64; 2],
    ) -> Result<f32, LevelError> {
        let hf = self.checked_level_heightfield(level)?;
        self.sample_heightfield_at_source(hf, source_xy)
    }

    /// Samples a [`PlayableLevel`]'s embedded heightfield at a level `[x, z]` point.
    pub fn sample_level_height_at_level_xz(
        &self,
        level: &PlayableLevel,
        level_xz: [f64; 2],
    ) -> Result<f32, LevelError> {
        let hf = self.checked_level_heightfield(level)?;
        self.sample_heightfield_at_level_xz(hf, level_xz)
    }

    /// Maps a source `[x, y]` landmark into level `[x, z]` and samples the portable heightfield
    /// elevation from `level`.
    pub fn locate_source_on_level(
        &self,
        level: &PlayableLevel,
        source_xy: [f64; 2],
    ) -> Result<MappedLevelPoint, LevelError> {
        let hf = self.checked_level_heightfield(level)?;
        let [norm_x, norm_z] = self.source_to_normalized(source_xy)?;
        let height = sample_validated_heightfield(hf, norm_x, norm_z)?;
        let world = f64::from(self.world_size);
        let half = world * 0.5;
        Ok(MappedLevelPoint {
            level_xz: [-half + norm_x * world, -half + norm_z * world],
            height,
        })
    }

    fn span_x(&self) -> f64 {
        (self.source_ncols - 1) as f64 * self.cell_size
    }

    fn span_y(&self) -> f64 {
        (self.source_nrows - 1) as f64 * self.cell_size
    }

    fn level_xz_to_normalized(&self, level_xz: [f64; 2]) -> Result<[f64; 2], LevelError> {
        let [lx, lz] = level_xz;
        if !lx.is_finite() || !lz.is_finite() {
            return Err(LevelError::NonFinite("level_xz".into()));
        }
        let world = f64::from(self.world_size);
        let half = world * 0.5;
        if lx < -half || lx > half || lz < -half || lz > half {
            return Err(LevelError::OutOfRange(format!(
                "level point ({lx}, {lz}) outside terrain extent [{}, {}]",
                -half, half
            )));
        }
        let norm_x = ((lx + half) / world).clamp(0.0, 1.0);
        let norm_z = ((lz + half) / world).clamp(0.0, 1.0);
        Ok([norm_x, norm_z])
    }

    fn checked_level_heightfield<'a>(
        &self,
        level: &'a PlayableLevel,
    ) -> Result<&'a TerrainHeightfield, LevelError> {
        if !level.terrain_world_size.is_finite() || level.terrain_world_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "level terrain_world_size must be finite and > 0".into(),
            ));
        }
        let expected = f64::from(self.world_size);
        let actual = f64::from(level.terrain_world_size);
        let tol = 1e-5 * expected.max(1.0);
        if (actual - expected).abs() > tol {
            return Err(LevelError::OutOfRange(format!(
                "level terrain_world_size {actual} does not match registration world_size {expected}"
            )));
        }
        level
            .heightfield
            .as_ref()
            .ok_or_else(|| LevelError::Malformed("level has no heightfield".into()))
    }
}

fn sample_validated_heightfield(
    heightfield: &TerrainHeightfield,
    norm_x: f64,
    norm_z: f64,
) -> Result<f32, LevelError> {
    if heightfield.ncols < 2 || heightfield.nrows < 2 {
        return Err(LevelError::OutOfRange(format!(
            "heightfield dimensions {}x{} must be at least 2x2",
            heightfield.ncols, heightfield.nrows
        )));
    }
    let expected = heightfield
        .ncols
        .checked_mul(heightfield.nrows)
        .ok_or_else(|| LevelError::OutOfRange("heightfield dimension overflow".into()))?;
    if heightfield.heights.len() != expected {
        return Err(LevelError::Malformed(format!(
            "heightfield length {} != {}x{}",
            heightfield.heights.len(),
            heightfield.ncols,
            heightfield.nrows
        )));
    }
    let sample = heightfield.sample_bilinear(norm_x as f32, norm_z as f32);
    if !sample.is_finite() {
        return Err(LevelError::NonFinite("heightfield sample".into()));
    }
    Ok(sample)
}

impl PlayableLevel {
    /// Opt-in ESRI ASCII Grid (`.asc`) importer returning both the normalized `PlayableLevel`
    /// and its in-memory [`GridRegistration`].
    ///
    /// Compared to [`PlayableLevel::from_esri_ascii_dem`], this path additionally validates:
    /// - finite, paired origin headers (`xllcorner`+`yllcorner` or `xllcenter`+`yllcenter`, never mixed),
    /// - finite, strictly positive `cellsize`,
    /// - no duplicate or trailing-token header lines and no headers interleaved after grid rows,
    /// - exact row widths matching `ncols` and exact row count matching `nrows`.
    ///
    /// Normalized heights, nodata replacement, downsampling to at most 129 samples per axis,
    /// and `BSLEVEL 1` serialization remain identical to [`PlayableLevel::from_esri_ascii_dem`].
    pub fn from_esri_ascii_dem_with_registration(
        name: impl Into<String>,
        ascii_grid: &str,
        world_size: f32,
        target_max_height: f32,
    ) -> Result<(Self, GridRegistration), LevelError> {
        let name = name.into();
        validate_safe_name(&name)?;
        if !world_size.is_finite() {
            return Err(LevelError::NonFinite("world_size".into()));
        }
        if world_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "world_size must be finite and > 0".into(),
            ));
        }
        if !target_max_height.is_finite() {
            return Err(LevelError::NonFinite("target_max_height".into()));
        }
        if target_max_height <= 0.0 {
            return Err(LevelError::OutOfRange(
                "target_max_height must be finite and > 0".into(),
            ));
        }

        let mut ncols: Option<usize> = None;
        let mut nrows: Option<usize> = None;
        let mut xllcorner: Option<f64> = None;
        let mut yllcorner: Option<f64> = None;
        let mut xllcenter: Option<f64> = None;
        let mut yllcenter: Option<f64> = None;
        let mut cellsize: Option<f64> = None;
        let mut nodata_seen = false;
        let mut nodata: f64 = -9999.0;

        let mut in_data = false;
        let mut registration: Option<GridRegistration> = None;
        let mut expected_cols = 0usize;
        let mut expected_rows = 0usize;
        let mut raw_values: Vec<f64> = Vec::new();
        let mut row_count = 0usize;

        for (line_idx, raw_line) in ascii_grid.lines().enumerate() {
            let line_no = line_idx + 1;
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(first) = parts.next() else {
                continue;
            };
            let key = first.to_ascii_lowercase();
            let is_header = matches!(
                key.as_str(),
                "ncols"
                    | "nrows"
                    | "xllcorner"
                    | "yllcorner"
                    | "xllcenter"
                    | "yllcenter"
                    | "cellsize"
                    | "nodata_value"
            );

            if is_header {
                if in_data {
                    return Err(LevelError::Malformed(format!(
                        "DEM line {line_no}: header '{key}' after grid data rows"
                    )));
                }
                let val_str = parts.next().ok_or_else(|| {
                    LevelError::Malformed(format!("DEM line {line_no}: missing {key}"))
                })?;
                if parts.next().is_some() {
                    return Err(LevelError::Malformed(format!(
                        "DEM line {line_no}: unexpected extra tokens on {key} header"
                    )));
                }
                match key.as_str() {
                    "ncols" => {
                        if ncols.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate ncols"
                            )));
                        }
                        ncols = Some(val_str.parse().map_err(|_| {
                            LevelError::Malformed(format!(
                                "DEM line {line_no}: bad ncols '{val_str}'"
                            ))
                        })?);
                    }
                    "nrows" => {
                        if nrows.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate nrows"
                            )));
                        }
                        nrows = Some(val_str.parse().map_err(|_| {
                            LevelError::Malformed(format!(
                                "DEM line {line_no}: bad nrows '{val_str}'"
                            ))
                        })?);
                    }
                    "xllcorner" => {
                        if xllcorner.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate xllcorner"
                            )));
                        }
                        xllcorner = Some(parse_finite_header_f64(val_str, "xllcorner", line_no)?);
                    }
                    "yllcorner" => {
                        if yllcorner.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate yllcorner"
                            )));
                        }
                        yllcorner = Some(parse_finite_header_f64(val_str, "yllcorner", line_no)?);
                    }
                    "xllcenter" => {
                        if xllcenter.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate xllcenter"
                            )));
                        }
                        xllcenter = Some(parse_finite_header_f64(val_str, "xllcenter", line_no)?);
                    }
                    "yllcenter" => {
                        if yllcenter.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate yllcenter"
                            )));
                        }
                        yllcenter = Some(parse_finite_header_f64(val_str, "yllcenter", line_no)?);
                    }
                    "cellsize" => {
                        if cellsize.is_some() {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate cellsize"
                            )));
                        }
                        cellsize = Some(parse_finite_header_f64(val_str, "cellsize", line_no)?);
                    }
                    "nodata_value" => {
                        if nodata_seen {
                            return Err(LevelError::Malformed(format!(
                                "DEM line {line_no}: duplicate nodata_value"
                            )));
                        }
                        nodata_seen = true;
                        nodata = parse_finite_header_f64(val_str, "nodata_value", line_no)?;
                    }
                    _ => unreachable!(),
                }
                continue;
            }

            if !in_data {
                let reg = finalize_dem_headers(
                    ncols, nrows, xllcorner, yllcorner, xllcenter, yllcenter, cellsize, world_size,
                )?;
                expected_cols = reg.source_ncols();
                expected_rows = reg.source_nrows();
                raw_values.reserve(expected_cols * expected_rows);
                registration = Some(reg);
                in_data = true;
            }

            if row_count >= expected_rows {
                return Err(LevelError::Malformed(format!(
                    "DEM line {line_no}: unexpected extra row (expected {expected_rows} rows)"
                )));
            }

            let v0: f64 = first.parse().map_err(|_| {
                LevelError::Malformed(format!("DEM line {line_no}: bad token '{first}'"))
            })?;
            let mut row_len = 1usize;
            raw_values.push(v0);
            for tok in parts {
                let v: f64 = tok.parse().map_err(|_| {
                    LevelError::Malformed(format!("DEM line {line_no}: bad cell '{tok}'"))
                })?;
                raw_values.push(v);
                row_len += 1;
            }
            if row_len != expected_cols {
                return Err(LevelError::Malformed(format!(
                    "DEM line {line_no}: row {row_count} has {row_len} cells, expected {expected_cols}"
                )));
            }
            row_count += 1;
        }

        let reg = match registration {
            Some(reg) => reg,
            None => finalize_dem_headers(
                ncols, nrows, xllcorner, yllcorner, xllcenter, yllcenter, cellsize, world_size,
            )?,
        };
        if row_count != reg.source_nrows() {
            return Err(LevelError::Malformed(format!(
                "DEM expected {} rows, found {row_count}",
                reg.source_nrows()
            )));
        }

        let level = build_level_from_dem_cells(
            name,
            reg.source_ncols(),
            reg.source_nrows(),
            nodata,
            raw_values,
            world_size,
            target_max_height,
        )?;
        Ok((level, reg))
    }
}

fn parse_finite_header_f64(raw: &str, key: &str, line_no: usize) -> Result<f64, LevelError> {
    let val: f64 = raw
        .parse()
        .map_err(|_| LevelError::Malformed(format!("DEM line {line_no}: bad {key} '{raw}'")))?;
    if !val.is_finite() {
        return Err(LevelError::NonFinite(format!("DEM line {line_no}: {key}")));
    }
    Ok(val)
}

#[allow(clippy::too_many_arguments)]
fn finalize_dem_headers(
    ncols: Option<usize>,
    nrows: Option<usize>,
    xllcorner: Option<f64>,
    yllcorner: Option<f64>,
    xllcenter: Option<f64>,
    yllcenter: Option<f64>,
    cellsize: Option<f64>,
    world_size: f32,
) -> Result<GridRegistration, LevelError> {
    let src_c = ncols.ok_or_else(|| LevelError::Malformed("DEM missing ncols".into()))?;
    let src_r = nrows.ok_or_else(|| LevelError::Malformed("DEM missing nrows".into()))?;
    if !(2..=MAX_DEM_DIMENSION).contains(&src_c) || !(2..=MAX_DEM_DIMENSION).contains(&src_r) {
        return Err(LevelError::OutOfRange(format!(
            "DEM dimensions {src_c}x{src_r} must be within 2..={MAX_DEM_DIMENSION}"
        )));
    }
    let cell_size = cellsize.ok_or_else(|| LevelError::Malformed("DEM missing cellsize".into()))?;

    match (xllcorner, yllcorner, xllcenter, yllcenter) {
        (Some(xc), Some(yc), None, None) => {
            GridRegistration::from_lower_left_corner(src_c, src_r, xc, yc, cell_size, world_size)
        }
        (None, None, Some(xc), Some(yc)) => {
            GridRegistration::new(src_c, src_r, xc, yc, cell_size, world_size)
        }
        (None, None, None, None) => Err(LevelError::Malformed(
            "DEM missing origin headers (expected xllcorner/yllcorner or xllcenter/yllcenter)"
                .into(),
        )),
        _ => Err(LevelError::Malformed(
            "DEM origin headers must be a paired xllcorner/yllcorner or xllcenter/yllcenter".into(),
        )),
    }
}
