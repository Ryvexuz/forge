//! Pure-Rust terrain analysis on [`DemGrid`]: Horn 3x3 hillshade and line-of-sight (`GAP18-03`).
//!
//! No GDAL dependency. Coordinates are in the DEM's planar CRS units (metres for projected
//! grids); Earth curvature and atmospheric refraction are ignored.

use crate::raster::DemGrid;
use foundation::jobs::ThreadPool;

/// DEMs with fewer cells than this are shaded inline by [`compute_hillshade`], where starting
/// worker threads would cost more than it saves.
const PARALLEL_MIN_CELLS: usize = 16_384;

/// Illumination parameters for [`compute_hillshade`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HillshadeParams {
    /// Sun azimuth in degrees clockwise from grid north (any finite value; wrapped).
    pub azimuth_deg: f64,
    /// Sun altitude above the horizon in degrees, in `[0, 90]`.
    pub altitude_deg: f64,
    /// Vertical exaggeration applied to elevations before gradients (`> 0`).
    pub z_factor: f64,
}

impl Default for HillshadeParams {
    /// Conventional cartographic default: sun from the north-west at 45 degrees, no exaggeration.
    fn default() -> Self {
        Self {
            azimuth_deg: 315.0,
            altitude_deg: 45.0,
            z_factor: 1.0,
        }
    }
}

impl HillshadeParams {
    /// Checks that all parameters are finite, `altitude_deg` lies in `[0, 90]`, and
    /// `z_factor > 0`.
    pub fn validate(&self) -> Result<(), String> {
        if !self.azimuth_deg.is_finite() {
            return Err(format!(
                "azimuth_deg must be finite, got {}",
                self.azimuth_deg
            ));
        }
        if !self.altitude_deg.is_finite() || !(0.0..=90.0).contains(&self.altitude_deg) {
            return Err(format!(
                "altitude_deg must be finite and in [0, 90], got {}",
                self.altitude_deg
            ));
        }
        if !self.z_factor.is_finite() || self.z_factor <= 0.0 {
            return Err(format!(
                "z_factor must be finite and positive, got {}",
                self.z_factor
            ));
        }
        Ok(())
    }
}

fn validate_dem(dem: &DemGrid) -> Result<(), String> {
    let expected = dem
        .ncols
        .checked_mul(dem.nrows)
        .ok_or("DEM dimensions overflow")?;
    if expected == 0 || dem.data.len() != expected {
        return Err(format!(
            "DEM data length {} does not match {}x{}",
            dem.data.len(),
            dem.ncols,
            dem.nrows
        ));
    }
    if !dem.cellsize.is_finite() || dem.cellsize <= 0.0 {
        return Err(format!(
            "DEM cellsize must be finite and positive, got {}",
            dem.cellsize
        ));
    }
    Ok(())
}

/// Computes a Horn (1981) 3x3 hillshade over every DEM cell.
///
/// Returns row-major values matching [`DemGrid::data`] (`row = 0` is the northern edge), each
/// the cosine of the angle between the surface normal and the sun direction clamped to
/// `[0, 1]`. A flat cell yields `sin(altitude)`.
///
/// Border cells use clamped (edge-replicated) neighbour indices. A cell is `None` when its
/// center or any cell of its (clamped) 3x3 neighbourhood is NODATA or non-finite.
///
/// Large DEMs are shaded in parallel by rows on all available cores; the result is bit-identical
/// to a single-threaded run.
pub fn compute_hillshade(
    dem: &DemGrid,
    params: HillshadeParams,
) -> Result<Vec<Option<f64>>, String> {
    let workers = if dem.data.len() < PARALLEL_MIN_CELLS {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    };
    compute_hillshade_with_workers(dem, params, workers)
}

/// [`compute_hillshade`] with an explicit worker-thread count.
///
/// At most one worker per DEM row is started. A count of `0` or `1` runs on the calling thread.
/// The output is bit-identical for every worker count.
pub fn compute_hillshade_with_workers(
    dem: &DemGrid,
    params: HillshadeParams,
    workers: usize,
) -> Result<Vec<Option<f64>>, String> {
    params.validate()?;
    validate_dem(dem)?;

    let az = params.azimuth_deg.to_radians();
    let alt = params.altitude_deg.to_radians();
    let (sin_alt, cos_alt) = alt.sin_cos();
    // Unit sun vector in (east, north, up).
    let sun_e = az.sin() * cos_alt;
    let sun_n = az.cos() * cos_alt;
    let z = params.z_factor;
    let denom = 8.0 * dem.cellsize;
    let last_col = dem.ncols - 1;
    let last_row = dem.nrows - 1;

    // Each output row reads only the immutable DEM, so rows may be shaded in any order.
    let shade_row = |row: usize, out: &mut Vec<Option<f64>>| {
        let rn = row.saturating_sub(1);
        let rs = (row + 1).min(last_row);
        for col in 0..dem.ncols {
            let cw = col.saturating_sub(1);
            let ce = (col + 1).min(last_col);
            let cell = || -> Option<f64> {
                dem.elev_at(col, row)?;
                // a b c
                // d e f
                // g h i
                let a = dem.elev_at(cw, rn)?;
                let b = dem.elev_at(col, rn)?;
                let c = dem.elev_at(ce, rn)?;
                let d = dem.elev_at(cw, row)?;
                let f = dem.elev_at(ce, row)?;
                let g = dem.elev_at(cw, rs)?;
                let h = dem.elev_at(col, rs)?;
                let i = dem.elev_at(ce, rs)?;
                let dz_de = z * ((c + 2.0 * f + i) - (a + 2.0 * d + g)) / denom;
                let dz_dn = z * ((a + 2.0 * b + c) - (g + 2.0 * h + i)) / denom;
                // Normal (-dz_de, -dz_dn, 1) / |.|, dotted with the sun vector.
                let shade = (sin_alt - dz_de * sun_e - dz_dn * sun_n)
                    / (1.0 + dz_de * dz_de + dz_dn * dz_dn).sqrt();
                shade.is_finite().then(|| shade.clamp(0.0, 1.0))
            };
            out.push(cell());
        }
    };

    let mut out = Vec::with_capacity(dem.data.len());
    let workers = workers.min(dem.nrows);
    if workers <= 1 {
        for row in 0..dem.nrows {
            shade_row(row, &mut out);
        }
        return Ok(out);
    }
    // `parallel_reduce` concatenates the rows in index order, whichever worker finished first.
    ThreadPool::new(workers)
        .parallel_reduce(
            dem.nrows,
            out,
            |row| {
                let mut values = Vec::with_capacity(dem.ncols);
                shade_row(row, &mut values);
                values
            },
            |mut acc, mut values| {
                acc.append(&mut values);
                acc
            },
        )
        .map_err(|row| format!("hillshade worker panicked on row {row}"))
}

/// Result of a [`line_of_sight`] query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineOfSightResult {
    /// `true` if no interior terrain sample rises above the sightline.
    pub visible: bool,
    /// Horizontal distance between observer and target in DEM units.
    pub distance_m: f64,
    /// Parametric position `t in (0, 1)` of the first sample where terrain exceeds the
    /// sightline, or `None` when visible.
    pub first_obstruction_t: Option<f64>,
    /// Largest height by which terrain exceeds the sightline (`0.0` when visible).
    pub max_obstruction_m: f64,
    /// Number of interior terrain samples evaluated (endpoints excluded).
    pub sample_count: usize,
}

/// Tests whether `tgt_xy` (raised `tgt_height_m` above ground) is visible from `obs_xy`
/// (raised `obs_height_m` above ground) over `dem`.
///
/// The ray is sampled at uniform parameters `t = k / n` for `k = 1..n`, where
/// `n = ceil(distance / step_m)`, so samples are at most `step_m` apart. Terrain uses
/// [`DemGrid::sample_bilinear`] and is compared to the straight sightline elevation
/// `z_obs + t * (z_tgt - z_obs)`; terrain strictly above the sightline obstructs.
///
/// Errors on non-finite or non-positive `step_m`, non-finite coordinates or heights,
/// endpoints outside the DEM or on NODATA, and NODATA samples along the ray.
pub fn line_of_sight(
    dem: &DemGrid,
    obs_xy: [f64; 2],
    obs_height_m: f64,
    tgt_xy: [f64; 2],
    tgt_height_m: f64,
    step_m: f64,
) -> Result<LineOfSightResult, String> {
    validate_dem(dem)?;
    if !step_m.is_finite() || step_m <= 0.0 {
        return Err(format!("step_m must be finite and positive, got {step_m}"));
    }
    if !obs_xy.iter().chain(&tgt_xy).all(|v| v.is_finite()) {
        return Err(format!(
            "observer/target coordinates must be finite, got {obs_xy:?} -> {tgt_xy:?}"
        ));
    }
    if !obs_height_m.is_finite() || !tgt_height_m.is_finite() {
        return Err(format!(
            "observer/target heights must be finite, got {obs_height_m} / {tgt_height_m}"
        ));
    }
    let ground = |p: [f64; 2], what: &str| {
        dem.sample_bilinear(p[0], p[1])
            .ok_or_else(|| format!("{what} {p:?} is outside the DEM or on NODATA"))
    };
    let z_obs = ground(obs_xy, "observer")? + obs_height_m;
    let z_tgt = ground(tgt_xy, "target")? + tgt_height_m;

    let dx = tgt_xy[0] - obs_xy[0];
    let dy = tgt_xy[1] - obs_xy[1];
    let distance_m = dx.hypot(dy);
    let steps = (distance_m / step_m).ceil();
    if !steps.is_finite() || steps > (u32::MAX as f64) {
        return Err(format!(
            "too many samples: distance {distance_m} with step_m {step_m}"
        ));
    }
    let n = (steps as usize).max(1);

    let mut first_obstruction_t = None;
    let mut max_obstruction_m = 0.0_f64;
    let mut sample_count = 0usize;
    for k in 1..n {
        let t = k as f64 / n as f64;
        let x = obs_xy[0] + t * dx;
        let y = obs_xy[1] + t * dy;
        let terrain = dem
            .sample_bilinear(x, y)
            .ok_or_else(|| format!("NODATA terrain along sightline at t={t} ({x}, {y})"))?;
        sample_count += 1;
        let excess = terrain - (z_obs + t * (z_tgt - z_obs));
        if excess > 0.0 {
            first_obstruction_t.get_or_insert(t);
            max_obstruction_m = max_obstruction_m.max(excess);
        }
    }

    Ok(LineOfSightResult {
        visible: first_obstruction_t.is_none(),
        distance_m,
        first_obstruction_t,
        max_obstruction_m,
        sample_count,
    })
}
