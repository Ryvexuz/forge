//! Fluid Sim <-> CFD / Render / MediaIO / AssetDb Bridge (`IW8-B`).
//!
//! Runs a deterministic `fluids` simulation (`SmokeSim`, `FireSim`, `FlipSim`,
//! or `SphSim`), computes 3D collocated velocity-field diagnostics via
//! `fluids::diagnostics::field_stats`, cross-checks the flow against a coupled
//! 2D `cfd` solver (`TurbulentFlow` / `BuoyantFlow`, `compute_flow_diagnostics`,
//! and `cfd::dimensionless` correlations), renders an orthographic volume pass
//! with `fluids::volume::render_volume_ppm` (round-trip verified with
//! `decode_ppm_p6`), composites a side-by-side preview PNG via
//! `mediaio::export_rgba_png_bytes`, and emits canonical simulation metrics
//! JSON plus a SHA-256 manifest JSON.
//!
//! Every artifact is written all-or-nothing to `<out_dir>/<name>/` without
//! following symlinks and registered in [`AssetDb`] under
//! `sim://fluid_sim_bridge/<name>/...` with explicit dependency edges
//! (`preview_png -> volume_ppm`, `metrics_json -> volume_ppm`, and
//! `manifest -> {volume_ppm, preview_png, metrics_json}`). Both the filesystem
//! and `AssetDb` roll back cleanly on any validation, simulation, render, or
//! I/O error.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use cfd::dimensionless::{self, Regime};
use cfd::{
    BoussinesqConfig, BuoyantFlow, FlowBoundary, FlowFieldDiagnostics, ThermalBoundary,
    ThermalConfig, ThermalScalar, ThermalWallBc, TurbulenceModel, TurbulentFlow,
    TurbulentFlowConfig, compute_flow_diagnostics,
};
use fluids::config::FluidsConfig;
use fluids::diagnostics::{CollocatedField, FieldStats, field_stats};
use fluids::fire::FireSim;
use fluids::flip::{FlipSim, clamped_bilinear_weights};
use fluids::pressure::{MacGrid, PressureSolveStats};
use fluids::smoke::SmokeSim;
use fluids::sph::{SphContinuityMetrics, SphSim};
use fluids::volume::{
    VolumeCamera, VolumeGrid, VolumeRenderParams, decode_ppm_p6, render_volume_ppm,
};
use foundation::json::{JsonValue, to_json_pretty};

/// Canonical schema identifier emitted in metrics and manifest JSON.
pub const FLUID_SIM_SCHEMA: &str = "forge.fluid_sim_bridge.v1";
/// URI prefix of every asset published by this bridge.
pub const URI_PREFIX: &str = "sim://fluid_sim_bridge";
/// Artifact roles in publication order.
pub const ROLES: [&str; 4] = ["volume_ppm", "preview_png", "metrics_json", "manifest"];
/// Maximum byte length of the bridge run name.
pub const MAX_NAME_LEN: usize = 64;
/// Minimum cells along any simulation grid axis.
pub const MIN_GRID_DIM: usize = 4;
/// Maximum cells along any simulation grid axis.
pub const MAX_GRID_DIM: usize = 48;
/// Maximum total cells (`nx * ny * nz`) allowed in one bridge run.
pub const MAX_TOTAL_CELLS: usize = 32_768;
/// Minimum grid spacing in meters.
pub const MIN_SPACING: f64 = 1e-3;
/// Maximum grid spacing in meters.
pub const MAX_SPACING: f64 = 1.0;
/// Minimum simulation time step in seconds.
pub const MIN_DT: f64 = 1e-5;
/// Maximum simulation time step in seconds.
pub const MAX_DT: f64 = 0.05;
/// Minimum fluid simulation steps.
pub const MIN_STEPS: usize = 1;
/// Maximum fluid simulation steps.
pub const MAX_STEPS: usize = 200;
/// Minimum coupled 2D CFD cross-check steps.
pub const MIN_CFD_STEPS: usize = 1;
/// Maximum coupled 2D CFD cross-check steps.
pub const MAX_CFD_STEPS: usize = 200;
/// Minimum height (and per-panel width) of the exported preview PNG in pixels.
pub const MIN_PREVIEW_DIM: u32 = 32;
/// Maximum width or height of the exported preview PNG in pixels.
pub const MAX_PREVIEW_DIM: u32 = 1_024;
/// Minimum temperature in Kelvin.
pub const MIN_TEMP_K: f64 = 100.0;
/// Maximum temperature in Kelvin.
pub const MAX_TEMP_K: f64 = 5_000.0;
/// Maximum fluid/smoke density bound.
pub const MAX_DENSITY: f64 = 10_000.0;
/// Maximum fuel concentration bound.
pub const MAX_FUEL: f64 = 100.0;
/// Maximum volume extinction coefficient `sigma`.
pub const MAX_SIGMA: f64 = 500.0;
/// Maximum thermal emission scale for volume rendering.
pub const MAX_EMISSION_SCALE: f64 = 50.0;
/// Maximum gravity magnitude in m/s^2.
pub const MAX_GRAVITY: f64 = 50.0;

/// Maximum per-axis dimension of the 2D CFD cross-check grid.
const CFD_CROSSCHECK_MAX_DIM: usize = 20;

/// Windows reserved device basenames rejected in names for cross-platform safety.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

// ------------------------------------------------------------------ errors

/// Errors returned by [`run_fluid_sim_bridge`]. Nothing is written or published on error.
#[derive(Debug, Clone, PartialEq)]
pub enum FluidSimBridgeError {
    /// Bridge name is empty, too long, reserved, or not path-safe.
    InvalidName(String),
    /// A spec field is out of range, non-finite, or physically inconsistent.
    InvalidSpec(String),
    /// Output directory path is unsafe (empty, non-UTF-8, control chars, or `..`).
    InvalidOutputDir(String),
    /// Fluid solver (`fluids`) failed or violated physical invariants.
    FluidSim(String),
    /// Velocity-field diagnostics (`fluids::diagnostics`) failed.
    Diagnostics(String),
    /// Coupled CFD cross-check or dimensionless correlation (`cfd`) failed.
    CfdCrossCheck(String),
    /// Volume rendering, PPM decode, or PNG encoding failed.
    Render(String),
    /// Filesystem operation failed or was refused (including symlinks).
    Io {
        /// Path involved.
        path: String,
        /// Failure description.
        message: String,
    },
    /// Publishing or verifying records in `AssetDb` failed.
    AssetDb(String),
}

impl fmt::Display for FluidSimBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(m) => write!(f, "invalid bridge name: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid fluid sim spec: {m}"),
            Self::InvalidOutputDir(m) => write!(f, "invalid output directory: {m}"),
            Self::FluidSim(m) => write!(f, "fluid simulation failure: {m}"),
            Self::Diagnostics(m) => write!(f, "velocity diagnostics failure: {m}"),
            Self::CfdCrossCheck(m) => write!(f, "CFD cross-check failure: {m}"),
            Self::Render(m) => write!(f, "volume/preview render failure: {m}"),
            Self::Io { path, message } => write!(f, "I/O failure at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failure: {m}"),
        }
    }
}

impl std::error::Error for FluidSimBridgeError {}

type BridgeResult<T> = Result<T, FluidSimBridgeError>;

fn invalid(msg: impl Into<String>) -> FluidSimBridgeError {
    FluidSimBridgeError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// Fluid simulation solver mode executed by the bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum FluidSimMode {
    /// 3D buoyancy-driven smoke plume (`fluids::smoke::SmokeSim`).
    SmokePlume {
        /// Grid dimensions `[nx, ny, nz]`.
        dims: [usize; 3],
        /// Uniform voxel spacing in meters.
        spacing: f64,
        /// Allow open outflow across the top `y = ny * spacing` boundary.
        open_top: bool,
        /// Ambient temperature in Kelvin.
        ambient_temp_k: f64,
        /// Spherical source center in normalized domain coordinates `[0..1]^3`.
        source_center_norm: [f64; 3],
        /// Source sphere radius in meters.
        source_radius_m: f64,
        /// Density added per injection.
        source_density: f64,
        /// Target source temperature in Kelvin (`>= ambient_temp_k`).
        source_temp_k: f64,
        /// Density buoyancy coefficient `alpha`.
        buoyancy_alpha: f64,
        /// Thermal buoyancy coefficient `beta`.
        buoyancy_beta: f64,
        /// Inject source on every step (`true`) or initial step only (`false`).
        continuous_source: bool,
    },
    /// 3D reacting fire plume with combustion, soot generation, and buoyancy (`fluids::fire::FireSim`).
    FirePlume {
        /// Grid dimensions `[nx, ny, nz]`.
        dims: [usize; 3],
        /// Uniform voxel spacing in meters.
        spacing: f64,
        /// Allow open outflow across the top boundary.
        open_top: bool,
        /// Ambient temperature in Kelvin.
        ambient_temp_k: f64,
        /// Ignition temperature threshold in Kelvin (`>= ambient_temp_k`).
        ignition_temp_k: f64,
        /// Spherical fuel/heat source center in normalized domain coordinates `[0..1]^3`.
        source_center_norm: [f64; 3],
        /// Source sphere radius in meters.
        source_radius_m: f64,
        /// Initial fuel amount injected into the source sphere.
        source_fuel: f64,
        /// Source temperature in Kelvin (`>= ambient_temp_k`).
        source_temp_k: f64,
        /// First-order burn rate (1/s).
        burn_rate: f64,
        /// Heat release per unit fuel burned (K).
        heat_release: f64,
        /// Soot density yield per unit fuel burned.
        soot_yield: f64,
        /// Density buoyancy coefficient `alpha`.
        buoyancy_alpha: f64,
        /// Thermal buoyancy coefficient `beta`.
        buoyancy_beta: f64,
    },
    /// 2D PIC/FLIP dam-break free-surface simulation (`fluids::flip::FlipSim`).
    FlipDamBreak {
        /// Domain cell counts `[nx, ny]`.
        dims: [usize; 2],
        /// Uniform grid spacing in meters.
        spacing: f64,
        /// Initial fluid column extent as fractions of `[lx, ly]`.
        column_frac: [f64; 2],
        /// Rest fluid density in kg/m^3.
        rho0: f64,
        /// Downward gravity magnitude in m/s^2.
        gravity: f64,
    },
    /// 2D weakly-compressible SPH dam-break simulation (`fluids::sph::SphSim`).
    SphDamBreak {
        /// Domain cell counts `[nx, ny]` defining `lx = nx * spacing`, `ly = ny * spacing`.
        dims: [usize; 2],
        /// Particle and diagnostic grid spacing in meters.
        spacing: f64,
        /// Initial fluid column extent as fractions of `[lx, ly]`.
        column_frac: [f64; 2],
        /// Rest fluid density in kg/m^3.
        rho0: f64,
        /// Downward gravity magnitude in m/s^2.
        gravity: f64,
        /// Artificial sound speed in m/s.
        sound_speed: f64,
    },
}

impl FluidSimMode {
    /// Stable mode identifier used in reports, JSON, and AssetDb metadata.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::SmokePlume { .. } => "smoke_plume",
            Self::FirePlume { .. } => "fire_plume",
            Self::FlipDamBreak { .. } => "flip_dam_break",
            Self::SphDamBreak { .. } => "sph_dam_break",
        }
    }

    /// 3D grid dimensions `[nx, ny, nz]` (2D modes use `nz = 1`).
    pub const fn grid_dims(&self) -> [usize; 3] {
        match *self {
            Self::SmokePlume { dims, .. } | Self::FirePlume { dims, .. } => dims,
            Self::FlipDamBreak { dims, .. } | Self::SphDamBreak { dims, .. } => {
                [dims[0], dims[1], 1]
            }
        }
    }

    /// Uniform cell spacing in meters.
    pub const fn spacing(&self) -> f64 {
        match *self {
            Self::SmokePlume { spacing, .. }
            | Self::FirePlume { spacing, .. }
            | Self::FlipDamBreak { spacing, .. }
            | Self::SphDamBreak { spacing, .. } => spacing,
        }
    }
}

/// SI thermophysical properties for CFD cross-checking and dimensionless numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluidPhysicalProps {
    /// Reference density `rho` (kg/m^3).
    pub reference_density: f64,
    /// Dynamic viscosity `mu` (Pa·s).
    pub dynamic_viscosity: f64,
    /// Specific heat capacity `c_p` (J/(kg·K)).
    pub specific_heat_cp: f64,
    /// Thermal conductivity `k` (W/(m·K)).
    pub thermal_conductivity: f64,
    /// Volumetric thermal expansion coefficient `beta` (1/K).
    pub thermal_expansion_beta: f64,
    /// Gravitational acceleration magnitude `g` (m/s^2).
    pub gravity_m_s2: f64,
}

impl FluidPhysicalProps {
    /// Standard dry air at ~293 K.
    pub const fn air() -> Self {
        Self {
            reference_density: 1.225,
            dynamic_viscosity: 1.81e-5,
            specific_heat_cp: 1_005.0,
            thermal_conductivity: 0.0257,
            thermal_expansion_beta: 1.0 / 293.15,
            gravity_m_s2: 9.81,
        }
    }

    /// Standard liquid water at ~293 K.
    pub const fn water() -> Self {
        Self {
            reference_density: 998.0,
            dynamic_viscosity: 1.002e-3,
            specific_heat_cp: 4_182.0,
            thermal_conductivity: 0.598,
            thermal_expansion_beta: 2.07e-4,
            gravity_m_s2: 9.81,
        }
    }
}

/// Volume ray-marching and composite preview PNG settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumePreviewSpec {
    /// Total preview PNG width in pixels (even; left half is volume ray-march, right half is CFD diagnostics).
    pub width: u32,
    /// Total preview PNG height in pixels.
    pub height: u32,
    /// Volume extinction coefficient `sigma` (`> 0`).
    pub sigma: f64,
    /// Ray-march step size expressed as a multiple of grid spacing (`0.1..=2.0`).
    pub step_size_ratio: f64,
    /// Linear scattering color in `[0, 1]^3`.
    pub scatter_color: [f64; 3],
    /// Background RGB8 color.
    pub background_rgb: [u8; 3],
    /// Thermal blackbody-style emission scale (`>= 0`).
    pub emission_scale: f64,
}

impl Default for VolumePreviewSpec {
    fn default() -> Self {
        Self {
            width: 128,
            height: 64,
            sigma: 4.5,
            step_size_ratio: 0.5,
            scatter_color: [0.85, 0.88, 0.94],
            background_rgb: [14, 18, 26],
            emission_scale: 0.0,
        }
    }
}

/// Full input specification for [`run_fluid_sim_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct FluidSimBridgeSpec {
    /// Path-safe bridge run name; artifacts are written to `out_dir/<name>/`.
    pub name: String,
    /// Fluid solver mode and solver parameters.
    pub mode: FluidSimMode,
    /// Number of fluid solver steps to run (`MIN_STEPS..=MAX_STEPS`).
    pub steps: usize,
    /// Fluid solver time step in seconds (`MIN_DT..=MAX_DT`).
    pub dt: f64,
    /// Number of coupled 2D CFD cross-check steps (`MIN_CFD_STEPS..=MAX_CFD_STEPS`).
    pub cfd_steps: usize,
    /// SI fluid properties for CFD coupling and dimensionless correlations.
    pub props: FluidPhysicalProps,
    /// Volume ray-march and PNG preview parameters.
    pub preview: VolumePreviewSpec,
}

impl FluidSimBridgeSpec {
    /// Default 3D buoyant smoke plume spec.
    pub fn smoke_plume(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: FluidSimMode::SmokePlume {
                dims: [10, 14, 10],
                spacing: 0.1,
                open_top: true,
                ambient_temp_k: 293.15,
                source_center_norm: [0.5, 0.25, 0.5],
                source_radius_m: 0.18,
                source_density: 1.5,
                source_temp_k: 450.0,
                buoyancy_alpha: 0.05,
                buoyancy_beta: 0.015,
                continuous_source: true,
            },
            steps: 8,
            dt: 0.02,
            cfd_steps: 10,
            props: FluidPhysicalProps::air(),
            preview: VolumePreviewSpec::default(),
        }
    }

    /// Default 3D combusting fire plume spec.
    pub fn fire_plume(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: FluidSimMode::FirePlume {
                dims: [10, 14, 10],
                spacing: 0.1,
                open_top: true,
                ambient_temp_k: 293.15,
                ignition_temp_k: 500.0,
                source_center_norm: [0.5, 0.25, 0.5],
                source_radius_m: 0.18,
                source_fuel: 2.0,
                source_temp_k: 750.0,
                burn_rate: 3.0,
                heat_release: 420.0,
                soot_yield: 1.2,
                buoyancy_alpha: 0.04,
                buoyancy_beta: 0.012,
            },
            steps: 8,
            dt: 0.02,
            cfd_steps: 10,
            props: FluidPhysicalProps::air(),
            preview: VolumePreviewSpec {
                sigma: 4.0,
                scatter_color: [0.55, 0.52, 0.50],
                emission_scale: 4.5,
                ..VolumePreviewSpec::default()
            },
        }
    }

    /// Default 2D PIC/FLIP dam-break spec.
    pub fn flip_dam_break(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: FluidSimMode::FlipDamBreak {
                dims: [16, 12],
                spacing: 0.05,
                column_frac: [0.375, 0.5],
                rho0: 1_000.0,
                gravity: 9.81,
            },
            steps: 6,
            dt: 0.01,
            cfd_steps: 10,
            props: FluidPhysicalProps::water(),
            preview: VolumePreviewSpec {
                sigma: 6.0,
                scatter_color: [0.22, 0.62, 0.92],
                emission_scale: 0.0,
                ..VolumePreviewSpec::default()
            },
        }
    }

    /// Default 2D weakly-compressible SPH dam-break spec.
    pub fn sph_dam_break(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            mode: FluidSimMode::SphDamBreak {
                dims: [16, 12],
                spacing: 0.05,
                column_frac: [0.375, 0.5],
                rho0: 1_000.0,
                gravity: 9.81,
                sound_speed: 18.0,
            },
            steps: 6,
            dt: 0.005,
            cfd_steps: 10,
            props: FluidPhysicalProps::water(),
            preview: VolumePreviewSpec {
                sigma: 6.0,
                scatter_color: [0.18, 0.72, 0.85],
                emission_scale: 0.0,
                ..VolumePreviewSpec::default()
            },
        }
    }

    /// Fail-closed validation of every field. No solver runs and nothing is
    /// written or published unless validation succeeds.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        if !(MIN_STEPS..=MAX_STEPS).contains(&self.steps) {
            return Err(invalid(format!(
                "steps {} outside {MIN_STEPS}..={MAX_STEPS}",
                self.steps
            )));
        }
        check_range("dt", self.dt, MIN_DT, MAX_DT)?;
        if !(MIN_CFD_STEPS..=MAX_CFD_STEPS).contains(&self.cfd_steps) {
            return Err(invalid(format!(
                "cfd_steps {} outside {MIN_CFD_STEPS}..={MAX_CFD_STEPS}",
                self.cfd_steps
            )));
        }
        validate_props(&self.props)?;
        validate_preview(&self.preview)?;

        match &self.mode {
            FluidSimMode::SmokePlume {
                dims,
                spacing,
                ambient_temp_k,
                source_center_norm,
                source_radius_m,
                source_density,
                source_temp_k,
                buoyancy_alpha,
                buoyancy_beta,
                continuous_source,
                ..
            } => {
                validate_grid_3d(*dims)?;
                check_range("spacing", *spacing, MIN_SPACING, MAX_SPACING)?;
                check_range("ambient_temp_k", *ambient_temp_k, MIN_TEMP_K, MAX_TEMP_K)?;
                check_range("source_temp_k", *source_temp_k, *ambient_temp_k, MAX_TEMP_K)?;
                validate_norm_center("source_center_norm", *source_center_norm)?;
                let max_extent = (*dims.iter().max().unwrap_or(&MIN_GRID_DIM) as f64) * (*spacing);
                check_range(
                    "source_radius_m",
                    *source_radius_m,
                    0.5 * (*spacing),
                    0.5 * max_extent,
                )?;
                check_strict_pos_max("source_density", *source_density, MAX_DENSITY)?;
                let max_accum = if *continuous_source {
                    *source_density * (self.steps as f64)
                } else {
                    *source_density
                };
                if !max_accum.is_finite() || max_accum > MAX_DENSITY {
                    return Err(invalid(format!(
                        "accumulated source_density {max_accum} exceeds {MAX_DENSITY}"
                    )));
                }
                check_range("buoyancy_alpha", *buoyancy_alpha, 0.0, 50.0)?;
                check_range("buoyancy_beta", *buoyancy_beta, 0.0, 50.0)?;
            }
            FluidSimMode::FirePlume {
                dims,
                spacing,
                ambient_temp_k,
                ignition_temp_k,
                source_center_norm,
                source_radius_m,
                source_fuel,
                source_temp_k,
                burn_rate,
                heat_release,
                soot_yield,
                buoyancy_alpha,
                buoyancy_beta,
                ..
            } => {
                validate_grid_3d(*dims)?;
                check_range("spacing", *spacing, MIN_SPACING, MAX_SPACING)?;
                check_range("ambient_temp_k", *ambient_temp_k, MIN_TEMP_K, MAX_TEMP_K)?;
                check_range(
                    "ignition_temp_k",
                    *ignition_temp_k,
                    *ambient_temp_k,
                    MAX_TEMP_K,
                )?;
                check_range("source_temp_k", *source_temp_k, *ambient_temp_k, MAX_TEMP_K)?;
                validate_norm_center("source_center_norm", *source_center_norm)?;
                let max_extent = (*dims.iter().max().unwrap_or(&MIN_GRID_DIM) as f64) * (*spacing);
                check_range(
                    "source_radius_m",
                    *source_radius_m,
                    0.5 * (*spacing),
                    0.5 * max_extent,
                )?;
                check_strict_pos_max("source_fuel", *source_fuel, MAX_FUEL)?;
                check_strict_pos_max("burn_rate", *burn_rate, 100.0)?;
                check_range("heat_release", *heat_release, 0.0, 5_000.0)?;
                check_range("soot_yield", *soot_yield, 0.0, 100.0)?;
                check_range("buoyancy_alpha", *buoyancy_alpha, 0.0, 50.0)?;
                check_range("buoyancy_beta", *buoyancy_beta, 0.0, 50.0)?;
            }
            FluidSimMode::FlipDamBreak {
                dims,
                spacing,
                column_frac,
                rho0,
                gravity,
            } => {
                validate_grid_2d(*dims)?;
                check_range("spacing", *spacing, MIN_SPACING, MAX_SPACING)?;
                validate_column_frac(*dims, *column_frac)?;
                check_range("rho0", *rho0, 1.0, MAX_DENSITY)?;
                check_strict_pos_max("gravity", *gravity, MAX_GRAVITY)?;
            }
            FluidSimMode::SphDamBreak {
                dims,
                spacing,
                column_frac,
                rho0,
                gravity,
                sound_speed,
            } => {
                validate_grid_2d(*dims)?;
                check_range("spacing", *spacing, MIN_SPACING, MAX_SPACING)?;
                validate_column_frac(*dims, *column_frac)?;
                check_range("rho0", *rho0, 1.0, MAX_DENSITY)?;
                check_strict_pos_max("gravity", *gravity, MAX_GRAVITY)?;
                check_range("sound_speed", *sound_speed, 1.0, 500.0)?;
            }
        }
        Ok(())
    }
}

fn check_finite(what: &str, v: f64) -> BridgeResult<()> {
    if !v.is_finite() {
        return Err(invalid(format!("{what} must be finite (got {v})")));
    }
    if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
        return Err(invalid(format!("{what} must not be subnormal (got {v})")));
    }
    Ok(())
}

fn check_range(what: &str, v: f64, lo: f64, hi: f64) -> BridgeResult<()> {
    check_finite(what, v)?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

fn check_strict_pos_max(what: &str, v: f64, hi: f64) -> BridgeResult<()> {
    check_finite(what, v)?;
    if v <= 0.0 || v > hi {
        return Err(invalid(format!("{what} {v} outside (0, {hi}]")));
    }
    Ok(())
}

fn validate_grid_3d(dims: [usize; 3]) -> BridgeResult<()> {
    for (axis, &d) in ["nx", "ny", "nz"].iter().zip(dims.iter()) {
        if !(MIN_GRID_DIM..=MAX_GRID_DIM).contains(&d) {
            return Err(invalid(format!(
                "grid {axis}={d} outside {MIN_GRID_DIM}..={MAX_GRID_DIM}"
            )));
        }
    }
    let total = dims[0]
        .checked_mul(dims[1])
        .and_then(|xy| xy.checked_mul(dims[2]))
        .ok_or_else(|| invalid("grid cell count overflows usize"))?;
    if total > MAX_TOTAL_CELLS {
        return Err(invalid(format!(
            "total cells {total} exceeds cap {MAX_TOTAL_CELLS}"
        )));
    }
    Ok(())
}

fn validate_grid_2d(dims: [usize; 2]) -> BridgeResult<()> {
    for (axis, &d) in ["nx", "ny"].iter().zip(dims.iter()) {
        if !(MIN_GRID_DIM..=MAX_GRID_DIM).contains(&d) {
            return Err(invalid(format!(
                "grid {axis}={d} outside {MIN_GRID_DIM}..={MAX_GRID_DIM}"
            )));
        }
    }
    let total = dims[0]
        .checked_mul(dims[1])
        .ok_or_else(|| invalid("grid cell count overflows usize"))?;
    if total > MAX_TOTAL_CELLS {
        return Err(invalid(format!(
            "total cells {total} exceeds cap {MAX_TOTAL_CELLS}"
        )));
    }
    Ok(())
}

fn validate_norm_center(what: &str, c: [f64; 3]) -> BridgeResult<()> {
    for (idx, &v) in c.iter().enumerate() {
        check_range(&format!("{what}[{idx}]"), v, 0.0, 1.0)?;
    }
    Ok(())
}

fn validate_column_frac(dims: [usize; 2], frac: [f64; 2]) -> BridgeResult<()> {
    for (idx, (&f, &d)) in frac.iter().zip(dims.iter()).enumerate() {
        check_range(&format!("column_frac[{idx}]"), f, 0.15, 0.85)?;
        let cells = ((d as f64) * f).round() as usize;
        if cells < 2 || cells >= d {
            return Err(invalid(format!(
                "column_frac[{idx}]={f} on dim {d} produces {cells} fluid cells (must be in 2..{d})"
            )));
        }
    }
    Ok(())
}

fn validate_props(p: &FluidPhysicalProps) -> BridgeResult<()> {
    check_range("reference_density", p.reference_density, 1e-3, MAX_DENSITY)?;
    check_range("dynamic_viscosity", p.dynamic_viscosity, 1e-7, 1_000.0)?;
    check_range("specific_heat_cp", p.specific_heat_cp, 1.0, 1e6)?;
    check_range(
        "thermal_conductivity",
        p.thermal_conductivity,
        1e-4,
        1_000.0,
    )?;
    check_range(
        "thermal_expansion_beta",
        p.thermal_expansion_beta,
        1e-7,
        1.0,
    )?;
    check_strict_pos_max("gravity_m_s2", p.gravity_m_s2, MAX_GRAVITY)?;
    let nu = p.dynamic_viscosity / p.reference_density;
    let pr = p.specific_heat_cp * p.dynamic_viscosity / p.thermal_conductivity;
    if !nu.is_finite() || nu <= 0.0 || !pr.is_finite() || pr <= 0.0 {
        return Err(invalid(
            "derived kinematic viscosity or Prandtl number is invalid",
        ));
    }
    Ok(())
}

fn validate_preview(p: &VolumePreviewSpec) -> BridgeResult<()> {
    let min_w = MIN_PREVIEW_DIM * 2;
    if !(min_w..=MAX_PREVIEW_DIM).contains(&p.width) || !p.width.is_multiple_of(2) {
        return Err(invalid(format!(
            "preview width {} must be even and in {min_w}..={MAX_PREVIEW_DIM}",
            p.width
        )));
    }
    if !(MIN_PREVIEW_DIM..=MAX_PREVIEW_DIM).contains(&p.height) {
        return Err(invalid(format!(
            "preview height {} outside {MIN_PREVIEW_DIM}..={MAX_PREVIEW_DIM}",
            p.height
        )));
    }
    check_strict_pos_max("preview.sigma", p.sigma, MAX_SIGMA)?;
    check_range("preview.step_size_ratio", p.step_size_ratio, 0.1, 2.0)?;
    for (c, &v) in p.scatter_color.iter().enumerate() {
        check_range(&format!("preview.scatter_color[{c}]"), v, 0.0, 1.0)?;
    }
    check_range(
        "preview.emission_scale",
        p.emission_scale,
        0.0,
        MAX_EMISSION_SCALE,
    )?;
    Ok(())
}

/// Checks that `name` is a safe single path component and URI segment:
/// `1..=MAX_NAME_LEN` bytes of ASCII `[A-Za-z0-9_-]`, not starting with `-`,
/// and not a Windows reserved device name.
pub fn validate_bridge_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(FluidSimBridgeError::InvalidName(format!(
            "length must be in 1..={MAX_NAME_LEN} bytes (got {})",
            name.len()
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(FluidSimBridgeError::InvalidName(format!(
            "{name:?} must contain only ASCII [A-Za-z0-9_-] (no separators, dots or control chars)"
        )));
    }
    if name.starts_with('-') {
        return Err(FluidSimBridgeError::InvalidName(format!(
            "{name:?} must not start with '-'"
        )));
    }
    if WINDOWS_RESERVED_NAMES.contains(&name.to_ascii_uppercase().as_str()) {
        return Err(FluidSimBridgeError::InvalidName(format!(
            "{name:?} is a reserved device name"
        )));
    }
    Ok(())
}

/// URI prefix of every asset published for run `name`.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

// ------------------------------------------------------------------ report

/// Mode-specific simulation summary metrics.
#[derive(Debug, Clone, PartialEq)]
pub enum ModeSummary {
    /// Metrics from `fluids::smoke::SmokeSim`.
    Smoke {
        initial_total_density: f64,
        final_total_density: f64,
        initial_centroid_y: f64,
        final_centroid_y: f64,
        peak_density: f64,
        min_temperature_k: f64,
        peak_temperature_k: f64,
        top_outflow_flux: f64,
        max_projection_iterations: usize,
        final_projection: PressureSolveStats,
    },
    /// Metrics from `fluids::fire::FireSim`.
    Fire {
        initial_total_fuel: f64,
        final_total_fuel: f64,
        total_fuel_consumed: f64,
        final_total_soot_density: f64,
        peak_temperature_k: f64,
        top_outflow_flux: f64,
        max_projection_iterations: usize,
        final_projection: PressureSolveStats,
    },
    /// Metrics from `fluids::flip::FlipSim`.
    Flip {
        particle_count: usize,
        total_substeps: usize,
        initial_occupied_volume: f64,
        final_occupied_volume: f64,
        front_x: f64,
        mid_column_height: f64,
        final_projection: Option<PressureSolveStats>,
    },
    /// Metrics from `fluids::sph::SphSim`.
    Sph {
        particle_count: usize,
        total_substeps: usize,
        initial_continuity: SphContinuityMetrics,
        final_continuity: SphContinuityMetrics,
        front_x: f64,
        mid_column_height: f64,
    },
}

/// Dimensionless flow numbers computed via `cfd::dimensionless`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DimensionlessSummary {
    /// Characteristic length `L` (m).
    pub characteristic_length_m: f64,
    /// Characteristic velocity `U` (m/s).
    pub characteristic_speed_m_s: f64,
    /// Characteristic temperature difference `|Delta T|` (K).
    pub delta_t_k: f64,
    /// Reynolds number `Re = rho * U * L / mu`.
    pub reynolds: f64,
    /// Prandtl number `Pr = cp * mu / k`.
    pub prandtl: f64,
    /// Péclet number `Pe = Re * Pr`.
    pub peclet: f64,
    /// Grashof number `Gr = g * beta * |Delta T| * L^3 / nu^2`.
    pub grashof: f64,
    /// Rayleigh number `Ra = Gr * Pr`.
    pub rayleigh: f64,
    /// Flow regime classification from `cfd::dimensionless::flow_regime`.
    pub regime: Regime,
}

/// Coupled 2D `cfd` cross-check diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct CfdCrossCheckReport {
    /// Grid dimensions `[nx, ny]` of the 2D CFD cross-check domain.
    pub grid_dims: [usize; 2],
    /// Whether the 2D cross-check ran buoyant thermal convection (`BuoyantFlow`) or shear cavity (`TurbulentFlow`).
    pub coupled_kind: &'static str,
    /// Number of 2D CFD steps executed.
    pub steps_executed: usize,
    /// Total simulated CFD cross-check time in seconds.
    pub sim_time_s: f64,
    /// Final maximum absolute cell divergence after sparse-Cholesky projection.
    pub max_divergence: f64,
    /// Unit-density kinetic energy per unit depth from `cfd::compute_flow_diagnostics`.
    pub kinetic_energy_per_m: f64,
    /// Enstrophy per unit depth from `cfd::compute_flow_diagnostics`.
    pub enstrophy_per_m: f64,
    /// Peak vorticity magnitude `max |omega|` from `cfd::compute_flow_diagnostics`.
    pub max_vorticity: f64,
    /// Peak cell-centered speed from `cfd::compute_flow_diagnostics`.
    pub max_cell_speed: f64,
    /// Volumetric inlet flux across left boundary.
    pub inlet_mass_flux: f64,
    /// Volumetric outlet flux across right boundary.
    pub outlet_mass_flux: f64,
    /// Wall Nusselt summary `(nu_hot, nu_cold, nu_mean)` for buoyant thermal runs.
    pub wall_nusselt: Option<(f64, f64, f64)>,
    /// Dimensionless numbers evaluated from the 3D fluid field + SI properties.
    pub dimensionless: DimensionlessSummary,
}

/// Summary statistics of the orthographic volume render and composite PNG.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumeRenderSummary {
    /// Width of the P6 PPM volume render panel in pixels.
    pub ppm_width: usize,
    /// Height of the P6 PPM volume render panel in pixels.
    pub ppm_height: usize,
    /// Number of volume-panel pixels differing from `background_rgb`.
    pub non_background_pixels: usize,
    /// Mean luminance (`0..=255`) across the decoded volume PPM.
    pub mean_luma: f64,
    /// Maximum RGB channel byte present in the decoded volume PPM.
    pub peak_channel: u8,
    /// Total exported preview PNG width in pixels.
    pub preview_width: u32,
    /// Total exported preview PNG height in pixels.
    pub preview_height: u32,
}

/// One published and atomically written artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FluidSimArtifact {
    /// Role in [`ROLES`].
    pub role: &'static str,
    /// File name inside `<out_dir>/<name>/`.
    pub file: &'static str,
    /// AssetDb URI.
    pub uri: String,
    /// Absolute/resolved path written on disk.
    pub path: PathBuf,
    /// AssetDb identifier.
    pub asset_id: AssetId,
    /// AssetDb kind.
    pub kind: AssetKind,
    /// Lowercase hex SHA-256 of the artifact bytes.
    pub sha256: String,
    /// Byte length of the artifact.
    pub byte_len: usize,
}

/// Complete report returned by [`run_fluid_sim_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct FluidSimBridgeReport {
    /// [`FLUID_SIM_SCHEMA`].
    pub schema: String,
    /// Bridge run name.
    pub name: String,
    /// Mode identifier (`smoke_plume`, `fire_plume`, `flip_dam_break`, `sph_dam_break`).
    pub mode: &'static str,
    /// Job output directory `<out_dir>/<name>`.
    pub out_dir: PathBuf,
    /// 3D grid dimensions `[nx, ny, nz]`.
    pub grid_dims: [usize; 3],
    /// Grid spacing in meters.
    pub spacing: f64,
    /// Number of fluid steps executed.
    pub steps_executed: usize,
    /// Final simulation time in seconds.
    pub sim_time_s: f64,
    /// 3D collocated velocity-field diagnostics from `fluids::diagnostics::field_stats`.
    pub field_stats: FieldStats,
    /// Mode-specific solver telemetry.
    pub mode_summary: ModeSummary,
    /// Coupled 2D CFD cross-check and dimensionless flow numbers.
    pub cfd_cross_check: CfdCrossCheckReport,
    /// Volume ray-march and composite PNG preview metrics.
    pub volume_render: VolumeRenderSummary,
    /// Canonical simulation metrics JSON.
    pub metrics_json: String,
    /// Canonical SHA-256 manifest JSON.
    pub manifest_json: String,
    /// Published artifacts in [`ROLES`] order.
    pub artifacts: Vec<FluidSimArtifact>,
}

impl FluidSimBridgeReport {
    /// Returns the artifact for `role` (see [`ROLES`]), if present.
    pub fn artifact(&self, role: &str) -> Option<&FluidSimArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------ internal simulation

struct SimOutput {
    grid_dims: [usize; 3],
    spacing: f64,
    sim_time_s: f64,
    ambient_temp_k: f64,
    peak_temp_k: f64,
    char_length_m: f64,
    density_field: Vec<f64>,
    temperature_field: Option<Vec<f64>>,
    field_stats: FieldStats,
    mode_summary: ModeSummary,
}

fn build_fluids_config() -> FluidsConfig {
    FluidsConfig {
        max_cells: MAX_TOTAL_CELLS,
        max_particles: 65_536,
        max_frames: 512,
        max_output_bytes: 134_217_728,
        max_iterations: 2_000,
        // Pin single-worker execution so SPH floating-point reductions are strictly deterministic.
        max_workers: 1,
        max_substeps: 256,
        max_config_bytes: 65_536,
        max_frame_bytes: 16_777_216,
        max_root_search_levels: 12,
        fixture_dir: "tests/fixtures".to_owned(),
        artifact_subdir: "fluid-sim-bridge".to_owned(),
        coarse_resolution: 16,
        fine_resolution: 24,
        sample_times: vec![0.1, 0.2],
        seed: 20_261_121,
        front_rel_tol: 0.10,
        height_l1_tol: 0.10,
        mass_rel_tol: 1e-6,
        divergence_tol: 1e-5,
        residual_tol: 1e-6,
        advection_tol: 0.02,
        image_tol: 0.02,
        spacing_min: 1e-4,
        spacing_max: 10.0,
        dt_min: 1e-6,
        dt_max: 0.1,
        density_min: 1e-3,
        density_max: 1e5,
        velocity_abs_max: 1e3,
        temperature_max: 1e4,
        fuel_max: 1e3,
    }
}

fn mac_to_collocated(grid: &MacGrid) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);
    let n = nx * ny * nz;
    let mut u_c = vec![0.0; n];
    let mut v_c = vec![0.0; n];
    let mut w_c = vec![0.0; n];
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let c = grid.cell_idx(i, j, k);
                u_c[c] = 0.5 * (grid.u[grid.u_idx(i, j, k)] + grid.u[grid.u_idx(i + 1, j, k)]);
                v_c[c] = 0.5 * (grid.v[grid.v_idx(i, j, k)] + grid.v[grid.v_idx(i, j + 1, k)]);
                w_c[c] = 0.5 * (grid.w[grid.w_idx(i, j, k)] + grid.w[grid.w_idx(i, j, k + 1)]);
            }
        }
    }
    (u_c, v_c, w_c)
}

fn compute_collocated_stats(
    dims: [usize; 3],
    spacing: f64,
    u: &[f64],
    v: &[f64],
    w: &[f64],
    density: f64,
    dt: f64,
) -> BridgeResult<FieldStats> {
    let field = CollocatedField {
        nx: dims[0],
        ny: dims[1],
        nz: dims[2],
        spacing,
        u,
        v,
        w,
    };
    let stats = field_stats(&field, density, dt)
        .map_err(|e| FluidSimBridgeError::Diagnostics(e.to_string()))?;
    let all_finite = stats.max_speed.is_finite()
        && stats.kinetic_energy.is_finite()
        && stats.max_abs_divergence.is_finite()
        && stats.rms_divergence.is_finite()
        && stats.max_vorticity.is_finite()
        && stats.enstrophy.is_finite()
        && stats.cfl.is_finite();
    if !all_finite {
        return Err(FluidSimBridgeError::Diagnostics(
            "computed FieldStats contains non-finite values".into(),
        ));
    }
    Ok(stats)
}

fn run_fluid_solver(spec: &FluidSimBridgeSpec, cfg: &FluidsConfig) -> BridgeResult<SimOutput> {
    match &spec.mode {
        FluidSimMode::SmokePlume {
            dims,
            spacing,
            open_top,
            ambient_temp_k,
            source_center_norm,
            source_radius_m,
            source_density,
            source_temp_k,
            buoyancy_alpha,
            buoyancy_beta,
            continuous_source,
        } => {
            let mut sim = SmokeSim::new(
                *dims,
                *spacing,
                *open_top,
                *ambient_temp_k,
                *buoyancy_alpha,
                *buoyancy_beta,
                true,
                cfg,
            )
            .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let center = [
                source_center_norm[0] * (dims[0] as f64) * (*spacing),
                source_center_norm[1] * (dims[1] as f64) * (*spacing),
                source_center_norm[2] * (dims[2] as f64) * (*spacing),
            ];
            sim.inject_sphere_source(
                center,
                *source_radius_m,
                *source_density,
                *source_temp_k,
                cfg,
            )
            .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let initial_total_density = sim.total_density();
            let initial_centroid_y = sim.density_centroid_y();
            if initial_total_density <= 0.0 {
                return Err(FluidSimBridgeError::FluidSim(
                    "smoke source sphere did not intersect any grid cells".into(),
                ));
            }
            let mut max_iters = 0usize;
            let mut last_proj = None;
            for step_idx in 0..spec.steps {
                if *continuous_source && step_idx > 0 {
                    sim.inject_sphere_source(
                        center,
                        *source_radius_m,
                        *source_density,
                        *source_temp_k,
                        cfg,
                    )
                    .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
                }
                let stats = sim
                    .step(spec.dt, cfg)
                    .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
                max_iters = max_iters.max(stats.iterations);
                last_proj = Some(stats);
            }
            let final_projection = last_proj.ok_or_else(|| {
                FluidSimBridgeError::FluidSim("no smoke steps were executed".into())
            })?;
            let (u_c, v_c, w_c) = mac_to_collocated(&sim.grid);
            let fstats = compute_collocated_stats(
                *dims,
                *spacing,
                &u_c,
                &v_c,
                &w_c,
                spec.props.reference_density,
                spec.dt,
            )?;
            let peak_density = sim.density.iter().copied().fold(0.0_f64, f64::max);
            let min_temperature_k = sim
                .temperature
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            let peak_temperature_k = sim
                .temperature
                .iter()
                .copied()
                .fold(*ambient_temp_k, f64::max);
            let final_total_density = sim.total_density();
            let final_centroid_y = sim.density_centroid_y();
            let top_outflow_flux = sim.top_outflow_flux();

            Ok(SimOutput {
                grid_dims: *dims,
                spacing: *spacing,
                sim_time_s: sim.time,
                ambient_temp_k: *ambient_temp_k,
                peak_temp_k: peak_temperature_k,
                char_length_m: (dims[1] as f64) * (*spacing),
                density_field: sim.density,
                temperature_field: Some(sim.temperature),
                field_stats: fstats,
                mode_summary: ModeSummary::Smoke {
                    initial_total_density,
                    final_total_density,
                    initial_centroid_y,
                    final_centroid_y,
                    peak_density,
                    min_temperature_k,
                    peak_temperature_k,
                    top_outflow_flux,
                    max_projection_iterations: max_iters,
                    final_projection,
                },
            })
        }
        FluidSimMode::FirePlume {
            dims,
            spacing,
            open_top,
            ambient_temp_k,
            ignition_temp_k,
            source_center_norm,
            source_radius_m,
            source_fuel,
            source_temp_k,
            burn_rate,
            heat_release,
            soot_yield,
            buoyancy_alpha,
            buoyancy_beta,
        } => {
            let mut sim = FireSim::new(
                *dims,
                *spacing,
                *open_top,
                *ambient_temp_k,
                *ignition_temp_k,
                *burn_rate,
                *heat_release,
                *soot_yield,
                *buoyancy_alpha,
                *buoyancy_beta,
                true,
                cfg,
            )
            .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let center = [
                source_center_norm[0] * (dims[0] as f64) * (*spacing),
                source_center_norm[1] * (dims[1] as f64) * (*spacing),
                source_center_norm[2] * (dims[2] as f64) * (*spacing),
            ];
            sim.inject_fuel_and_heat(center, *source_radius_m, *source_fuel, *source_temp_k, cfg)
                .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let initial_total_fuel = sim.total_fuel();
            if initial_total_fuel <= 0.0 {
                return Err(FluidSimBridgeError::FluidSim(
                    "fire fuel source sphere did not intersect any grid cells".into(),
                ));
            }
            let mut total_fuel_consumed = 0.0;
            let mut max_iters = 0usize;
            let mut peak_temperature_k = *ambient_temp_k;
            let mut last_proj = None;
            for _ in 0..spec.steps {
                let stats = sim
                    .step(spec.dt, cfg)
                    .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
                total_fuel_consumed += stats.fuel_consumed;
                peak_temperature_k = peak_temperature_k.max(stats.peak_temperature);
                max_iters = max_iters.max(stats.projection.iterations);
                last_proj = Some(stats.projection);
            }
            let final_projection = last_proj.ok_or_else(|| {
                FluidSimBridgeError::FluidSim("no fire steps were executed".into())
            })?;
            let (u_c, v_c, w_c) = mac_to_collocated(&sim.smoke.grid);
            let fstats = compute_collocated_stats(
                *dims,
                *spacing,
                &u_c,
                &v_c,
                &w_c,
                spec.props.reference_density,
                spec.dt,
            )?;
            let final_total_fuel = sim.total_fuel();
            let final_total_soot_density = sim.smoke.total_density();
            let top_outflow_flux = sim.smoke.top_outflow_flux();
            // Participating medium for volume rendering combines soot and unburned fuel vapor.
            let render_density: Vec<f64> = sim
                .smoke
                .density
                .iter()
                .zip(sim.fuel.iter())
                .map(|(&s, &f)| s + 0.25 * f)
                .collect();

            Ok(SimOutput {
                grid_dims: *dims,
                spacing: *spacing,
                sim_time_s: sim.smoke.time,
                ambient_temp_k: *ambient_temp_k,
                peak_temp_k: peak_temperature_k,
                char_length_m: (dims[1] as f64) * (*spacing),
                density_field: render_density,
                temperature_field: Some(sim.smoke.temperature),
                field_stats: fstats,
                mode_summary: ModeSummary::Fire {
                    initial_total_fuel,
                    final_total_fuel,
                    total_fuel_consumed,
                    final_total_soot_density,
                    peak_temperature_k,
                    top_outflow_flux,
                    max_projection_iterations: max_iters,
                    final_projection,
                },
            })
        }
        FluidSimMode::FlipDamBreak {
            dims,
            spacing,
            column_frac,
            rho0,
            gravity,
        } => {
            let lx = (dims[0] as f64) * (*spacing);
            let ly = (dims[1] as f64) * (*spacing);
            let bx_max = ((dims[0] as f64) * column_frac[0]).round() * (*spacing);
            let by_max = ((dims[1] as f64) * column_frac[1]).round() * (*spacing);
            let mut sim = FlipSim::new_block(
                lx, ly, 0.0, bx_max, 0.0, by_max, *spacing, *rho0, *gravity, true, cfg,
            )
            .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let (_, initial_occupied_volume) = sim
                .reconstruct_occupied_volume()
                .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let mut total_substeps = 0usize;
            for _ in 0..spec.steps {
                total_substeps += sim
                    .step(spec.dt, cfg)
                    .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            }
            let (phi, final_occupied_volume) = sim
                .reconstruct_occupied_volume()
                .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let (u_c, v_c, w_c) = mac_to_collocated(&sim.grid);
            let dims_3d = [sim.grid.nx, sim.grid.ny, 1];
            let fstats =
                compute_collocated_stats(dims_3d, *spacing, &u_c, &v_c, &w_c, *rho0, spec.dt)?;
            let front_x = sim.front_x();
            let mid_column_height = sim.height_at_x(0.5 * bx_max, *spacing);
            let particle_count = sim.pos.len();
            let final_projection = sim.last_projection;
            let density_field: Vec<f64> = phi.into_iter().map(|v| v.max(0.0)).collect();

            Ok(SimOutput {
                grid_dims: dims_3d,
                spacing: *spacing,
                sim_time_s: sim.time,
                ambient_temp_k: 293.15,
                peak_temp_k: 293.15,
                char_length_m: by_max,
                density_field,
                temperature_field: None,
                field_stats: fstats,
                mode_summary: ModeSummary::Flip {
                    particle_count,
                    total_substeps,
                    initial_occupied_volume,
                    final_occupied_volume,
                    front_x,
                    mid_column_height,
                    final_projection,
                },
            })
        }
        FluidSimMode::SphDamBreak {
            dims,
            spacing,
            column_frac,
            rho0,
            gravity,
            sound_speed,
        } => {
            let lx = (dims[0] as f64) * (*spacing);
            let ly = (dims[1] as f64) * (*spacing);
            let bx_max = ((dims[0] as f64) * column_frac[0]).round() * (*spacing);
            let by_max = ((dims[1] as f64) * column_frac[1]).round() * (*spacing);
            let mut sim = SphSim::new_block(
                lx,
                ly,
                0.0,
                bx_max,
                0.0,
                by_max,
                *spacing,
                *rho0,
                *gravity,
                *sound_speed,
                true,
                cfg,
            )
            .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            let initial_continuity = sim.continuity_metrics();
            let mut total_substeps = 0usize;
            for _ in 0..spec.steps {
                total_substeps += sim
                    .step(spec.dt, cfg)
                    .map_err(|e| FluidSimBridgeError::FluidSim(e.to_string()))?;
            }
            let final_continuity = sim.continuity_metrics();
            let (nx, ny) = (dims[0], dims[1]);
            let cells = nx * ny;
            let mut u_c = vec![0.0_f64; cells];
            let mut v_c = vec![0.0_f64; cells];
            let w_c = vec![0.0_f64; cells];
            let mut weights_sum = vec![0.0_f64; cells];
            let mut density_field = vec![0.0_f64; cells];
            for idx in 0..sim.pos.len() {
                let p = sim.pos[idx];
                let vel = sim.vel[idx];
                let rho_rel = (sim.rho[idx] / *rho0).max(0.0);
                for (i, j, w) in clamped_bilinear_weights(
                    p[0],
                    p[1],
                    0.5 * (*spacing),
                    0.5 * (*spacing),
                    *spacing,
                    nx,
                    ny,
                ) {
                    let c = i + nx * j;
                    u_c[c] += vel[0] * w;
                    v_c[c] += vel[1] * w;
                    weights_sum[c] += w;
                    density_field[c] += rho_rel * w;
                }
            }
            for c in 0..cells {
                if weights_sum[c] > 0.0 {
                    u_c[c] /= weights_sum[c];
                    v_c[c] /= weights_sum[c];
                }
            }
            let dims_3d = [nx, ny, 1];
            let fstats =
                compute_collocated_stats(dims_3d, *spacing, &u_c, &v_c, &w_c, *rho0, spec.dt)?;
            let front_x = sim.front_x();
            let mid_column_height = sim.height_at_x(0.5 * bx_max, *spacing);
            let particle_count = sim.pos.len();

            Ok(SimOutput {
                grid_dims: dims_3d,
                spacing: *spacing,
                sim_time_s: sim.time,
                ambient_temp_k: 293.15,
                peak_temp_k: 293.15,
                char_length_m: by_max,
                density_field,
                temperature_field: None,
                field_stats: fstats,
                mode_summary: ModeSummary::Sph {
                    particle_count,
                    total_substeps,
                    initial_continuity,
                    final_continuity,
                    front_x,
                    mid_column_height,
                },
            })
        }
    }
}

// --------------------------------------------------------- CFD cross-check

struct CfdCrossCheckResult {
    report: CfdCrossCheckReport,
    diagnostics: FlowFieldDiagnostics,
}

fn run_cfd_cross_check(
    spec: &FluidSimBridgeSpec,
    sim: &SimOutput,
) -> BridgeResult<CfdCrossCheckResult> {
    let props = &spec.props;
    let u_char = sim.field_stats.max_speed;
    let l_char = sim.char_length_m;
    let delta_t = (sim.peak_temp_k - sim.ambient_temp_k).max(0.0);
    let nu_kin = props.dynamic_viscosity / props.reference_density;

    let re = dimensionless::reynolds(
        props.reference_density,
        u_char,
        l_char,
        props.dynamic_viscosity,
    )
    .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("reynolds: {e}")))?;
    let pr = dimensionless::prandtl(
        props.specific_heat_cp,
        props.dynamic_viscosity,
        props.thermal_conductivity,
    )
    .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("prandtl: {e}")))?;
    let pe = dimensionless::peclet(re, pr)
        .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("peclet: {e}")))?;
    let gr = dimensionless::grashof(
        props.gravity_m_s2,
        props.thermal_expansion_beta,
        delta_t,
        l_char,
        nu_kin,
    )
    .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("grashof: {e}")))?;
    let ra = dimensionless::rayleigh(gr, pr)
        .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("rayleigh: {e}")))?;
    let regime = dimensionless::flow_regime(re)
        .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("flow_regime: {e}")))?;

    let dim_summary = DimensionlessSummary {
        characteristic_length_m: l_char,
        characteristic_speed_m_s: u_char,
        delta_t_k: delta_t,
        reynolds: re,
        prandtl: pr,
        peclet: pe,
        grashof: gr,
        rayleigh: ra,
        regime,
    };

    let cfd_nx = sim.grid_dims[0].clamp(MIN_GRID_DIM, CFD_CROSSCHECK_MAX_DIM);
    let cfd_ny = sim.grid_dims[1].clamp(MIN_GRID_DIM, CFD_CROSSCHECK_MAX_DIM);
    let lx = (sim.grid_dims[0] as f64) * sim.spacing;
    let ly = (sim.grid_dims[1] as f64) * sim.spacing;
    let solid = vec![false; cfd_nx * cfd_ny];

    match spec.mode {
        FluidSimMode::SmokePlume { .. } | FluidSimMode::FirePlume { .. } => {
            // Coupled 2D Boussinesq natural-convection cavity matched to the plume cross-section.
            let t_cold = sim.ambient_temp_k;
            let t_hot = sim.peak_temp_k.max(t_cold + 5.0);
            let t_mid = 0.5 * (t_hot + t_cold);
            // Keep explicit thermal diffusion responsive on coarse cross-check grids.
            let nu_cfd = nu_kin.max(1e-3 * lx);
            let flow_cfg = TurbulentFlowConfig {
                nx: cfd_nx,
                ny: cfd_ny,
                lx,
                ly,
                nu: nu_cfd,
                boundary: FlowBoundary::cavity(0.0),
                turbulence: TurbulenceModel::Laminar,
                body_force: [0.0, 0.0],
            };
            let flow = TurbulentFlow::new(flow_cfg, solid)
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("flow init: {e}")))?;
            let thermal_boundary = ThermalBoundary {
                left: ThermalWallBc::FixedTemperature(t_hot),
                right: ThermalWallBc::FixedTemperature(t_cold),
                bottom: ThermalWallBc::Adiabatic,
                top: ThermalWallBc::Adiabatic,
                obstacle: ThermalWallBc::Adiabatic,
                inflow_t: None,
            };
            let mut thermal_cfg = ThermalConfig::from_prandtl(nu_cfd, pr, t_mid, thermal_boundary)
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("thermal config: {e}")))?;
            thermal_cfg.rho_cp = props.reference_density * props.specific_heat_cp;
            let thermal = ThermalScalar::new(&flow, thermal_cfg)
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("thermal init: {e}")))?;
            let boussinesq = BoussinesqConfig {
                gravity_m_s2: props.gravity_m_s2,
                beta_per_k: props.thermal_expansion_beta,
                t_ref_k: t_mid,
            };
            let mut buoyant = BuoyantFlow::new(flow, thermal, boussinesq)
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("buoyant init: {e}")))?;

            let mut sim_time_s = 0.0;
            for _ in 0..spec.cfd_steps {
                let dt_limit = buoyant.max_stable_dt();
                if !dt_limit.is_finite() || dt_limit <= 0.0 {
                    return Err(FluidSimBridgeError::CfdCrossCheck(
                        "non-positive stable dt in coupled buoyant CFD".into(),
                    ));
                }
                let step_dt = (0.5 * dt_limit).min(spec.dt);
                buoyant.step(step_dt).map_err(|e| {
                    FluidSimBridgeError::CfdCrossCheck(format!("buoyant step: {e}"))
                })?;
                sim_time_s += step_dt;
            }
            let max_div = buoyant.flow.max_divergence();
            let diag = compute_flow_diagnostics(&buoyant.flow);
            let nusselt = buoyant
                .wall_nusselt_summary()
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("wall nusselt: {e}")))?;
            let max_cell_speed = diag.cell_speed.iter().copied().fold(0.0_f64, f64::max);
            verify_cfd_diagnostics(max_div, &diag)?;

            Ok(CfdCrossCheckResult {
                report: CfdCrossCheckReport {
                    grid_dims: [cfd_nx, cfd_ny],
                    coupled_kind: "boussinesq_natural_convection",
                    steps_executed: spec.cfd_steps,
                    sim_time_s,
                    max_divergence: max_div,
                    kinetic_energy_per_m: diag.kinetic_energy_per_m,
                    enstrophy_per_m: diag.enstrophy_per_m,
                    max_vorticity: diag.max_vorticity,
                    max_cell_speed,
                    inlet_mass_flux: diag.inlet_mass_flux,
                    outlet_mass_flux: diag.outlet_mass_flux,
                    wall_nusselt: Some(nusselt),
                    dimensionless: dim_summary,
                },
                diagnostics: diag,
            })
        }
        FluidSimMode::FlipDamBreak { .. } | FluidSimMode::SphDamBreak { .. } => {
            // Matched 2D laminar shear cavity driven at the free-surface characteristic speed.
            let lid_speed = u_char.max(0.05);
            let nu_cfd = nu_kin.max(1e-3 * lx);
            let flow_cfg = TurbulentFlowConfig {
                nx: cfd_nx,
                ny: cfd_ny,
                lx,
                ly,
                nu: nu_cfd,
                boundary: FlowBoundary::cavity(lid_speed),
                turbulence: TurbulenceModel::Laminar,
                body_force: [0.0, 0.0],
            };
            let mut flow = TurbulentFlow::new(flow_cfg, solid)
                .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("flow init: {e}")))?;

            let mut sim_time_s = 0.0;
            for _ in 0..spec.cfd_steps {
                let dt_limit = flow.max_stable_dt();
                if !dt_limit.is_finite() || dt_limit <= 0.0 {
                    return Err(FluidSimBridgeError::CfdCrossCheck(
                        "non-positive stable dt in CFD cavity".into(),
                    ));
                }
                let step_dt = (0.5 * dt_limit).min(spec.dt);
                flow.step(step_dt)
                    .map_err(|e| FluidSimBridgeError::CfdCrossCheck(format!("cfd step: {e}")))?;
                sim_time_s += step_dt;
            }
            let max_div = flow.max_divergence();
            let diag = compute_flow_diagnostics(&flow);
            let max_cell_speed = diag.cell_speed.iter().copied().fold(0.0_f64, f64::max);
            verify_cfd_diagnostics(max_div, &diag)?;

            Ok(CfdCrossCheckResult {
                report: CfdCrossCheckReport {
                    grid_dims: [cfd_nx, cfd_ny],
                    coupled_kind: "laminar_shear_cavity",
                    steps_executed: spec.cfd_steps,
                    sim_time_s,
                    max_divergence: max_div,
                    kinetic_energy_per_m: diag.kinetic_energy_per_m,
                    enstrophy_per_m: diag.enstrophy_per_m,
                    max_vorticity: diag.max_vorticity,
                    max_cell_speed,
                    inlet_mass_flux: diag.inlet_mass_flux,
                    outlet_mass_flux: diag.outlet_mass_flux,
                    wall_nusselt: None,
                    dimensionless: dim_summary,
                },
                diagnostics: diag,
            })
        }
    }
}

fn verify_cfd_diagnostics(max_div: f64, diag: &FlowFieldDiagnostics) -> BridgeResult<()> {
    if !max_div.is_finite() || max_div > 1e-6 {
        return Err(FluidSimBridgeError::CfdCrossCheck(format!(
            "CFD divergence {max_div} exceeded tolerance 1e-6"
        )));
    }
    if !diag.kinetic_energy_per_m.is_finite()
        || diag.kinetic_energy_per_m < 0.0
        || !diag.enstrophy_per_m.is_finite()
        || diag.enstrophy_per_m < 0.0
        || !diag.max_vorticity.is_finite()
        || diag.max_vorticity < 0.0
        || !diag.inlet_mass_flux.is_finite()
        || !diag.outlet_mass_flux.is_finite()
    {
        return Err(FluidSimBridgeError::CfdCrossCheck(
            "CFD FlowFieldDiagnostics produced non-finite or negative energy/enstrophy".into(),
        ));
    }
    Ok(())
}

// --------------------------------------------- volume render & PNG preview

struct RenderedMedia {
    ppm_bytes: Vec<u8>,
    png_bytes: Vec<u8>,
    summary: VolumeRenderSummary,
}

fn render_volume_and_preview(
    spec: &FluidSimBridgeSpec,
    sim: &SimOutput,
    cfd_res: &CfdCrossCheckResult,
    fluids_cfg: &FluidsConfig,
) -> BridgeResult<RenderedMedia> {
    let [nx, ny, nz] = sim.grid_dims;
    let h = sim.spacing;
    let (lx, ly, lz) = ((nx as f64) * h, (ny as f64) * h, (nz as f64) * h);
    let panel_w = (spec.preview.width / 2) as usize;
    let panel_h = spec.preview.height as usize;

    let vol_grid = VolumeGrid {
        nx,
        ny,
        nz,
        spacing: h,
        origin: [0.0, 0.0, 0.0],
        density: &sim.density_field,
        temperature: sim.temperature_field.as_deref(),
    };
    let camera = VolumeCamera {
        origin: [0.5 * lx, 0.5 * ly, -h.max(0.5 * lz)],
        forward: [0.0, 0.0, 1.0],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        width: panel_w,
        height: panel_h,
        ortho_width: lx * 1.1,
        ortho_height: ly * 1.1,
    };
    let render_params = VolumeRenderParams {
        sigma: spec.preview.sigma,
        step_size: spec.preview.step_size_ratio * h,
        scatter_color: spec.preview.scatter_color,
        background_rgb: spec.preview.background_rgb,
        ambient_temperature: sim.ambient_temp_k,
        emission_scale: spec.preview.emission_scale,
    };

    let ppm_bytes = render_volume_ppm(&vol_grid, &camera, &render_params, fluids_cfg)
        .map_err(|e| FluidSimBridgeError::Render(format!("render_volume_ppm: {e}")))?;
    let decoded = decode_ppm_p6(&ppm_bytes)
        .map_err(|e| FluidSimBridgeError::Render(format!("decode_ppm_p6: {e}")))?;
    if decoded.width != panel_w || decoded.height != panel_h {
        return Err(FluidSimBridgeError::Render(format!(
            "decoded PPM size {}x{} != expected {panel_w}x{panel_h}",
            decoded.width, decoded.height
        )));
    }

    let bg = spec.preview.background_rgb;
    let mut non_background_pixels = 0usize;
    let mut luma_sum = 0.0_f64;
    let mut peak_channel = 0_u8;
    for rgb in decoded.pixels.as_chunks::<3>().0 {
        if *rgb != bg {
            non_background_pixels += 1;
        }
        luma_sum +=
            0.2126 * f64::from(rgb[0]) + 0.7152 * f64::from(rgb[1]) + 0.0722 * f64::from(rgb[2]);
        peak_channel = peak_channel.max(rgb[0]).max(rgb[1]).max(rgb[2]);
    }
    let pixel_count = (panel_w * panel_h).max(1) as f64;
    let mean_luma = luma_sum / pixel_count;

    // Composite side-by-side RGBA8 image:
    // Left half: exact decoded P6 volume ray-march.
    // Right half: top = CFD cell-speed heatmap, bottom = CFD signed vorticity heatmap.
    let total_w = spec.preview.width as usize;
    let total_h = spec.preview.height as usize;
    let mut rgba = vec![0_u8; total_w * total_h * 4];

    for y in 0..panel_h {
        for x in 0..panel_w {
            let src = (y * panel_w + x) * 3;
            let dst = (y * total_w + x) * 4;
            rgba[dst] = decoded.pixels[src];
            rgba[dst + 1] = decoded.pixels[src + 1];
            rgba[dst + 2] = decoded.pixels[src + 2];
            rgba[dst + 3] = 255;
        }
    }

    let [cfd_nx, cfd_ny] = cfd_res.report.grid_dims;
    let max_speed = cfd_res.report.max_cell_speed.max(1e-12);
    let max_vort = cfd_res.report.max_vorticity.max(1e-12);
    let half_h = total_h / 2;

    for y in 0..total_h {
        let is_top = y < half_h;
        let sub_h = if is_top { half_h } else { total_h - half_h }.max(1);
        let local_y = if is_top { y } else { y - half_h };
        // Flip y so j = cfd_ny - 1 is at the top of each subpanel.
        let v_norm = 1.0 - (local_y as f64 + 0.5) / (sub_h as f64);
        for x in 0..panel_w {
            let u_norm = (x as f64 + 0.5) / (panel_w as f64);
            let rgb = if is_top {
                let speed = sample_bilinear_2d(
                    &cfd_res.diagnostics.cell_speed,
                    cfd_nx,
                    cfd_ny,
                    u_norm,
                    v_norm,
                );
                inferno_ramp((speed / max_speed).clamp(0.0, 1.0))
            } else {
                let omega = sample_bilinear_2d(
                    &cfd_res.diagnostics.vorticity,
                    cfd_nx,
                    cfd_ny,
                    u_norm,
                    v_norm,
                );
                let t = 0.5 + 0.5 * (omega / max_vort).clamp(-1.0, 1.0);
                coolwarm_ramp(t)
            };
            let dst = (y * total_w + (panel_w + x)) * 4;
            rgba[dst] = rgb[0];
            rgba[dst + 1] = rgb[1];
            rgba[dst + 2] = rgb[2];
            rgba[dst + 3] = 255;
        }
    }

    // Draw crisp 1-pixel panel dividers.
    let divider = [72_u8, 78, 90, 255];
    for y in 0..total_h {
        let idx = (y * total_w + panel_w) * 4;
        rgba[idx..idx + 4].copy_from_slice(&divider);
    }
    for x in panel_w..total_w {
        let idx = (half_h * total_w + x) * 4;
        rgba[idx..idx + 4].copy_from_slice(&divider);
    }

    let png_bytes = mediaio::export_rgba_png_bytes(spec.preview.width, spec.preview.height, &rgba)
        .map_err(|e| FluidSimBridgeError::Render(format!("export_rgba_png_bytes: {e}")))?;

    Ok(RenderedMedia {
        ppm_bytes,
        png_bytes,
        summary: VolumeRenderSummary {
            ppm_width: decoded.width,
            ppm_height: decoded.height,
            non_background_pixels,
            mean_luma,
            peak_channel,
            preview_width: spec.preview.width,
            preview_height: spec.preview.height,
        },
    })
}

fn sample_bilinear_2d(values: &[f64], nx: usize, ny: usize, u: f64, v: f64) -> f64 {
    let gx = (u * (nx as f64) - 0.5).clamp(0.0, (nx - 1) as f64);
    let gy = (v * (ny as f64) - 0.5).clamp(0.0, (ny - 1) as f64);
    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let tx = gx - (i0 as f64);
    let ty = gy - (j0 as f64);
    let c00 = values[j0 * nx + i0];
    let c10 = values[j0 * nx + i1];
    let c01 = values[j1 * nx + i0];
    let c11 = values[j1 * nx + i1];
    let c0 = c00 * (1.0 - tx) + c10 * tx;
    let c1 = c01 * (1.0 - tx) + c11 * tx;
    c0 * (1.0 - ty) + c1 * ty
}

fn eval_ramp(stops: &[[u8; 3]], t: f64) -> [u8; 3] {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let segs = (stops.len() - 1) as f64;
    let pos = t * segs;
    let lo = (pos.floor() as usize).min(stops.len() - 2);
    let frac = pos - (lo as f64);
    let a = stops[lo];
    let b = stops[lo + 1];
    [
        (f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * frac)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * frac)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f64::from(a[2]) + (f64::from(b[2]) - f64::from(a[2])) * frac)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

fn inferno_ramp(t: f64) -> [u8; 3] {
    const STOPS: [[u8; 3]; 5] = [
        [4, 4, 16],
        [85, 15, 109],
        [186, 54, 85],
        [249, 140, 10],
        [252, 255, 164],
    ];
    eval_ramp(&STOPS, t)
}

fn coolwarm_ramp(t: f64) -> [u8; 3] {
    const STOPS: [[u8; 3]; 5] = [
        [59, 76, 192],
        [141, 176, 254],
        [221, 221, 221],
        [244, 154, 123],
        [180, 4, 38],
    ];
    eval_ramp(&STOPS, t)
}

// ------------------------------------------------------ JSON serialization

fn js(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn ju(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn jf(v: f64) -> JsonValue {
    let clean = if v == 0.0 { 0.0 } else { v };
    JsonValue::Float(clean)
}

fn jobj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let map: BTreeMap<String, JsonValue> = entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    JsonValue::Object(map)
}

fn projection_json(p: &PressureSolveStats) -> JsonValue {
    jobj(vec![
        ("iterations", ju(p.iterations)),
        ("abs_residual", jf(p.abs_residual)),
        ("rel_residual", jf(p.rel_residual)),
        ("dt_div_rms", jf(p.dt_div_rms)),
        ("fluid_cells", ju(p.fluid_cells)),
    ])
}

fn continuity_json(c: &SphContinuityMetrics) -> JsonValue {
    jobj(vec![
        ("total_mass", jf(c.total_mass)),
        ("mean_rho", jf(c.mean_rho)),
        ("mean_rho_ratio", jf(c.mean_rho_ratio)),
        ("min_rho_ratio", jf(c.min_rho_ratio)),
        ("max_rho_ratio", jf(c.max_rho_ratio)),
        ("effective_volume", jf(c.effective_volume)),
        ("bbox_area", jf(c.bbox_area)),
        ("velocity_divergence_rms", jf(c.velocity_divergence_rms)),
    ])
}

fn build_metrics_json(
    spec: &FluidSimBridgeSpec,
    sim: &SimOutput,
    cfd: &CfdCrossCheckReport,
    vol: &VolumeRenderSummary,
) -> BridgeResult<String> {
    let mode_metrics = match &sim.mode_summary {
        ModeSummary::Smoke {
            initial_total_density,
            final_total_density,
            initial_centroid_y,
            final_centroid_y,
            peak_density,
            min_temperature_k,
            peak_temperature_k,
            top_outflow_flux,
            max_projection_iterations,
            final_projection,
        } => jobj(vec![
            ("initial_total_density", jf(*initial_total_density)),
            ("final_total_density", jf(*final_total_density)),
            ("initial_centroid_y", jf(*initial_centroid_y)),
            ("final_centroid_y", jf(*final_centroid_y)),
            ("peak_density", jf(*peak_density)),
            ("min_temperature_k", jf(*min_temperature_k)),
            ("peak_temperature_k", jf(*peak_temperature_k)),
            ("top_outflow_flux", jf(*top_outflow_flux)),
            ("max_projection_iterations", ju(*max_projection_iterations)),
            ("final_projection", projection_json(final_projection)),
        ]),
        ModeSummary::Fire {
            initial_total_fuel,
            final_total_fuel,
            total_fuel_consumed,
            final_total_soot_density,
            peak_temperature_k,
            top_outflow_flux,
            max_projection_iterations,
            final_projection,
        } => jobj(vec![
            ("initial_total_fuel", jf(*initial_total_fuel)),
            ("final_total_fuel", jf(*final_total_fuel)),
            ("total_fuel_consumed", jf(*total_fuel_consumed)),
            ("final_total_soot_density", jf(*final_total_soot_density)),
            ("peak_temperature_k", jf(*peak_temperature_k)),
            ("top_outflow_flux", jf(*top_outflow_flux)),
            ("max_projection_iterations", ju(*max_projection_iterations)),
            ("final_projection", projection_json(final_projection)),
        ]),
        ModeSummary::Flip {
            particle_count,
            total_substeps,
            initial_occupied_volume,
            final_occupied_volume,
            front_x,
            mid_column_height,
            final_projection,
        } => jobj(vec![
            ("particle_count", ju(*particle_count)),
            ("total_substeps", ju(*total_substeps)),
            ("initial_occupied_volume", jf(*initial_occupied_volume)),
            ("final_occupied_volume", jf(*final_occupied_volume)),
            ("front_x", jf(*front_x)),
            ("mid_column_height", jf(*mid_column_height)),
            (
                "final_projection",
                match final_projection {
                    Some(p) => projection_json(p),
                    None => JsonValue::Null,
                },
            ),
        ]),
        ModeSummary::Sph {
            particle_count,
            total_substeps,
            initial_continuity,
            final_continuity,
            front_x,
            mid_column_height,
        } => jobj(vec![
            ("particle_count", ju(*particle_count)),
            ("total_substeps", ju(*total_substeps)),
            ("initial_continuity", continuity_json(initial_continuity)),
            ("final_continuity", continuity_json(final_continuity)),
            ("front_x", jf(*front_x)),
            ("mid_column_height", jf(*mid_column_height)),
        ]),
    };

    let d = &cfd.dimensionless;
    let cfd_json = jobj(vec![
        (
            "grid_dims",
            JsonValue::Array(vec![ju(cfd.grid_dims[0]), ju(cfd.grid_dims[1])]),
        ),
        ("coupled_kind", js(cfd.coupled_kind)),
        ("steps_executed", ju(cfd.steps_executed)),
        ("sim_time_s", jf(cfd.sim_time_s)),
        ("max_divergence", jf(cfd.max_divergence)),
        ("kinetic_energy_per_m", jf(cfd.kinetic_energy_per_m)),
        ("enstrophy_per_m", jf(cfd.enstrophy_per_m)),
        ("max_vorticity", jf(cfd.max_vorticity)),
        ("max_cell_speed", jf(cfd.max_cell_speed)),
        ("inlet_mass_flux", jf(cfd.inlet_mass_flux)),
        ("outlet_mass_flux", jf(cfd.outlet_mass_flux)),
        (
            "wall_nusselt",
            match cfd.wall_nusselt {
                Some((nh, nc, nm)) => jobj(vec![
                    ("nu_hot", jf(nh)),
                    ("nu_cold", jf(nc)),
                    ("nu_mean", jf(nm)),
                ]),
                None => JsonValue::Null,
            },
        ),
        (
            "dimensionless",
            jobj(vec![
                ("characteristic_length_m", jf(d.characteristic_length_m)),
                ("characteristic_speed_m_s", jf(d.characteristic_speed_m_s)),
                ("delta_t_k", jf(d.delta_t_k)),
                ("reynolds", jf(d.reynolds)),
                ("prandtl", jf(d.prandtl)),
                ("peclet", jf(d.peclet)),
                ("grashof", jf(d.grashof)),
                ("rayleigh", jf(d.rayleigh)),
                ("regime", js(&d.regime.to_string())),
            ]),
        ),
    ]);

    let fs = &sim.field_stats;
    let root = jobj(vec![
        ("schema", js(FLUID_SIM_SCHEMA)),
        ("name", js(&spec.name)),
        ("mode", js(spec.mode.id())),
        ("steps", ju(spec.steps)),
        ("dt", jf(spec.dt)),
        ("sim_time_s", jf(sim.sim_time_s)),
        (
            "grid",
            jobj(vec![
                (
                    "dims",
                    JsonValue::Array(vec![
                        ju(sim.grid_dims[0]),
                        ju(sim.grid_dims[1]),
                        ju(sim.grid_dims[2]),
                    ]),
                ),
                ("spacing", jf(sim.spacing)),
                (
                    "domain_m",
                    JsonValue::Array(vec![
                        jf((sim.grid_dims[0] as f64) * sim.spacing),
                        jf((sim.grid_dims[1] as f64) * sim.spacing),
                        jf((sim.grid_dims[2] as f64) * sim.spacing),
                    ]),
                ),
            ]),
        ),
        (
            "field_stats",
            jobj(vec![
                ("max_speed", jf(fs.max_speed)),
                ("kinetic_energy", jf(fs.kinetic_energy)),
                ("max_abs_divergence", jf(fs.max_abs_divergence)),
                ("rms_divergence", jf(fs.rms_divergence)),
                ("max_vorticity", jf(fs.max_vorticity)),
                ("enstrophy", jf(fs.enstrophy)),
                ("cfl", jf(fs.cfl)),
            ]),
        ),
        ("mode_metrics", mode_metrics),
        ("cfd_cross_check", cfd_json),
        (
            "volume_render",
            jobj(vec![
                ("ppm_width", ju(vol.ppm_width)),
                ("ppm_height", ju(vol.ppm_height)),
                ("non_background_pixels", ju(vol.non_background_pixels)),
                ("mean_luma", jf(vol.mean_luma)),
                ("peak_channel", ju(usize::from(vol.peak_channel))),
                ("preview_width", ju(vol.preview_width as usize)),
                ("preview_height", ju(vol.preview_height as usize)),
            ]),
        ),
    ]);
    let mut out = to_json_pretty(&root).map_err(|e| FluidSimBridgeError::AssetDb(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

type StagedEntry = (&'static str, &'static str, AssetKind, Vec<u8>);

fn build_manifest_json(
    spec: &FluidSimBridgeSpec,
    entries: &[StagedEntry],
    deps: &[(&str, &str)],
) -> BridgeResult<String> {
    let prefix = bridge_uri_prefix(&spec.name);
    let artifacts_map: BTreeMap<String, JsonValue> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            (
                (*role).to_owned(),
                jobj(vec![
                    ("file", js(file)),
                    ("uri", js(&format!("{prefix}/{file}"))),
                    ("kind", js(&kind.to_string())),
                    ("sha256", js(&sha256_hex(bytes))),
                    ("bytes", ju(bytes.len())),
                ]),
            )
        })
        .collect();
    let deps_arr: Vec<JsonValue> = deps
        .iter()
        .map(|(dep, on)| jobj(vec![("dependent", js(dep)), ("depends_on", js(on))]))
        .collect();

    let dims = spec.mode.grid_dims();
    let root = jobj(vec![
        ("schema", js(FLUID_SIM_SCHEMA)),
        ("name", js(&spec.name)),
        ("uri_prefix", js(&prefix)),
        ("mode", js(spec.mode.id())),
        (
            "grid_dims",
            JsonValue::Array(vec![ju(dims[0]), ju(dims[1]), ju(dims[2])]),
        ),
        ("spacing", jf(spec.mode.spacing())),
        ("steps", ju(spec.steps)),
        ("dt", jf(spec.dt)),
        ("cfd_steps", ju(spec.cfd_steps)),
        (
            "preview",
            jobj(vec![
                ("width", ju(spec.preview.width as usize)),
                ("height", ju(spec.preview.height as usize)),
            ]),
        ),
        ("artifacts", JsonValue::Object(artifacts_map)),
        ("dependencies", JsonValue::Array(deps_arr)),
    ]);
    let mut out = to_json_pretty(&root).map_err(|e| FluidSimBridgeError::AssetDb(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

// --------------------------------------------------------- safe file output

fn io_msg(path: &Path, message: impl fmt::Display) -> FluidSimBridgeError {
    FluidSimBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rejects empty, non-UTF-8, control-character, and `..` traversal paths, and
/// normalizes trailing `/` or `/.` so `symlink_metadata` inspects the target
/// path itself rather than resolving a symlink.
pub fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let bad = |m: &str| FluidSimBridgeError::InvalidOutputDir(m.to_owned());
    if out_dir.as_os_str().is_empty() {
        return Err(bad("out_dir must not be empty"));
    }
    let Some(s) = out_dir.to_str() else {
        return Err(bad("out_dir must be valid UTF-8"));
    };
    if s.chars().any(char::is_control) {
        return Err(bad("out_dir contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(bad("out_dir must not contain '..' traversal"));
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(bad("out_dir normalizes to an empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, or `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_msg(path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink or file).
fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

/// Creates `dir` and any missing parents one level at a time, refusing symlinks
/// both on the nearest existing ancestor and on every created directory.
fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = dir;
    loop {
        match lstat(cur)? {
            Some(meta) => {
                require_real_dir(cur, &meta)?;
                require_real_ancestors(cur)?;
                break;
            }
            None => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_msg(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.fluid-staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_msg(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

fn require_real_ancestors(dir: &Path) -> BridgeResult<()> {
    let mut prefix = PathBuf::new();
    for component in dir.components() {
        prefix.push(component);
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = lstat(&prefix)?.ok_or_else(|| io_msg(&prefix, "directory disappeared"))?;
        require_real_dir(&prefix, &meta)?;
    }
    Ok(())
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, std::fs::Metadata>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<&std::fs::Metadata> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let current = lstat(path)?.ok_or_else(changed)?;
        if !Self::same_file(ours, &current) {
            return Err(changed());
        }
        Ok(ours)
    }

    fn same_object(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ours.dev() == current.dev() && ours.ino() == current.ino()
        }
        #[cfg(not(unix))]
        {
            ours.created().ok() == current.created().ok()
        }
    }

    fn same_file(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        current.is_file()
            && Self::same_object(ours, current)
            && ours.len() == current.len()
            && ours.modified().ok() == current.modified().ok()
    }

    fn rename_tracked(
        source: &Path,
        target: &Path,
        expected: &std::fs::Metadata,
    ) -> std::io::Result<std::fs::Metadata> {
        // NTFS can give a renamed file the creation time of a recent
        // occupant. Capture the new identity from the same open object,
        // not from a path which could already have changed hands.
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            let file = std::fs::OpenOptions::new().access_mode(0).open(source)?;
            if !Self::same_file(expected, &file.metadata()?) {
                return Err(std::io::Error::other("file changed before rename"));
            }
            file
        };
        std::fs::rename(source, target)?;
        // Never turn a completed move into an unrecorded failure. If the
        // refresh fails, retain the pre-move snapshot for strict checks.
        #[cfg(windows)]
        if let Ok(after) = handle.metadata() {
            return Ok(after);
        }
        Ok(expected.clone())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        require_real_ancestors(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            require_real_ancestors(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_msg(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_msg(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_msg(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_msg(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    // A path lookup after close alone might adopt another writer's file.
    // Compare against the open handle, then track the final timestamp.
    let owned = f.metadata().map_err(|e| io_msg(path, e))?;
    drop(f);
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "staged file disappeared"))?;
    if !meta.is_file() || !StageCleanup::same_object(&owned, &meta) || owned.len() != meta.len() {
        return Err(io_msg(path, "staged file changed during write"));
    }
    cleanup.files.insert(path.to_owned(), meta);
    written.map_err(|e| io_msg(path, e))
}

/// Writes `files` into `job_dir` atomically (temp staging dir + rename) with
/// symlink refusal and full rollback on failure.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }
    let staging = create_staging_dir(out_dir, name)?;
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename has already consumed the stage. Do not touch
    // that name again, even if another writer immediately reuses it.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(FluidSimBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Fluid Sim published, cleanup failed: {error}"
            );
        }
    }
    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> BridgeResult<()> {
    for (file, bytes) in files {
        #[cfg(test)]
        if files.last().is_some_and(|(last, _)| last == file) {
            rollback_tests::before_last_write(&staging.join(file));
        }
        require_real_ancestors(staging)?;
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        require_real_ancestors(staging)?;
        let entries = std::fs::read_dir(staging).map_err(|e| io_msg(staging, e))?;
        for item in entries {
            let path = item.map_err(|e| io_msg(staging, e))?.path();
            if !cleanup.files.contains_key(&path) {
                return Err(io_msg(&path, "unexpected entry in staging directory"));
            }
        }
        for path in cleanup.files.keys() {
            cleanup.check_file(path)?;
        }
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_msg(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_msg(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            require_real_ancestors(job_dir)?;
            require_real_ancestors(&backup)?;
            let old = lstat(&target)?;
            let had_previous = old.is_some();
            if let Some(meta) = old {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                let meta = StageCleanup::rename_tracked(&target, &previous, &meta)
                    .map_err(|e| io_msg(&target, e))?;
                cleanup.files.insert(previous.clone(), meta);
            }
            done.push((file, had_previous, None));
            #[cfg(test)]
            if done.len() == files.len() {
                rollback_tests::before_last_install(staging, &target);
            }
            require_real_ancestors(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            require_real_ancestors(staging)?;
            let staged_meta = cleanup.check_file(&staged)?;
            let meta = StageCleanup::rename_tracked(&staged, &target, staged_meta)
                .map_err(|e| io_msg(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some((bytes, meta));
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            require_real_ancestors(job_dir)?;
            let current = lstat(&target)?;
            if let Some(meta) = &current {
                let changed = || io_msg(&target, "target occupied or edited");
                let (expected, owned) = installed.as_ref().ok_or_else(changed)?;
                if !StageCleanup::same_file(owned, meta) || meta.len() != expected.len() as u64 {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_msg(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_msg(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                require_real_ancestors(&backup)?;
                cleanup.check_file(&previous)?;
                // A failed rename leaves the prior file recoverable. Never
                // delete an incumbent first to make a restore succeed.
                std::fs::rename(&previous, &target).map_err(|e| io_msg(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_msg(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore failed: {problem}. Recovery backup: {}",
                    previous.display()
                )
            } else {
                format!("rollback failed: {problem}")
            };
            if let FluidSimBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// ------------------------------------------------------------- entry point

/// Runs the Fluid Sim <-> CFD / Render / MediaIO / AssetDb bridge, writes the
/// artifacts atomically to `out_dir/<name>/`, and registers them in `db`.
///
/// Fails closed: `spec` and `out_dir` are validated and every simulation, CFD
/// cross-check, volume render, PNG encode, JSON metric, and manifest digest is
/// computed and verified before anything touches disk or `db`. Database writes
/// are staged on a clone of `db` and committed only after every file is
/// atomically in place, so any error leaves both `db` and `out_dir` unchanged.
pub fn run_fluid_sim_bridge(
    spec: &FluidSimBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<FluidSimBridgeReport, FluidSimBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let job_dir = out_dir.join(&spec.name);

    let fluids_cfg = build_fluids_config();
    let sim = run_fluid_solver(spec, &fluids_cfg)?;
    let cfd_res = run_cfd_cross_check(spec, &sim)?;
    let media = render_volume_and_preview(spec, &sim, &cfd_res, &fluids_cfg)?;
    let metrics_json = build_metrics_json(spec, &sim, &cfd_res.report, &media.summary)?;

    let deps: [(&str, &str); 5] = [
        ("preview_png", "volume_ppm"),
        ("metrics_json", "volume_ppm"),
        ("manifest", "volume_ppm"),
        ("manifest", "preview_png"),
        ("manifest", "metrics_json"),
    ];

    let mut entries: Vec<StagedEntry> = vec![
        (
            "volume_ppm",
            "volume_render.ppm",
            AssetKind::Texture,
            media.ppm_bytes,
        ),
        (
            "preview_png",
            "fluid_preview.png",
            AssetKind::Texture,
            media.png_bytes,
        ),
        (
            "metrics_json",
            "fluid_metrics.json",
            AssetKind::Generic,
            metrics_json.as_bytes().to_vec(),
        ),
    ];
    let manifest_json = build_manifest_json(spec, &entries, &deps)?;
    entries.push((
        "manifest",
        "fluid_manifest.json",
        AssetKind::Generic,
        manifest_json.as_bytes().to_vec(),
    ));

    // Stage into a cloned AssetDb so any failure rolls back `db`.
    let prefix = bridge_uri_prefix(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for (role, file, kind, bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_owned(), "fluid_sim_bridge".to_owned()),
            ("schema".to_owned(), FLUID_SIM_SCHEMA.to_owned()),
            ("name".to_owned(), spec.name.clone()),
            ("mode".to_owned(), spec.mode.id().to_owned()),
            ("role".to_owned(), (*role).to_owned()),
            (
                "format".to_owned(),
                file.rsplit('.').next().unwrap_or("").to_owned(),
            ),
            ("sha256".to_owned(), sha256.clone()),
        ]);
        let asset_id = staged.upsert(uri.clone(), *kind, bytes.clone(), metadata);
        artifacts.push(FluidSimArtifact {
            role,
            file,
            uri,
            path: job_dir.join(file),
            asset_id,
            kind: *kind,
            sha256,
            byte_len: bytes.len(),
        });
    }

    let id_for = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| FluidSimBridgeError::AssetDb(format!("{role} not staged")))
    };
    for (dependent_role, depends_on_role) in deps {
        let dep_id = id_for(dependent_role)?;
        let on_id = id_for(depends_on_role)?;
        staged
            .add_dependency(dep_id, on_id)
            .map_err(|e| FluidSimBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(FluidSimBridgeError::AssetDb(format!(
                "{} digest verification failed after staging",
                a.uri
            )));
        }
    }

    // Write every file atomically, then commit the staged database.
    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (*file, bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(FluidSimBridgeReport {
        schema: FLUID_SIM_SCHEMA.to_owned(),
        name: spec.name.clone(),
        mode: spec.mode.id(),
        out_dir: job_dir,
        grid_dims: sim.grid_dims,
        spacing: sim.spacing,
        steps_executed: spec.steps,
        sim_time_s: sim.sim_time_s,
        field_stats: sim.field_stats,
        mode_summary: sim.mode_summary,
        cfd_cross_check: cfd_res.report,
        volume_render: media.summary,
        metrics_json,
        manifest_json,
        artifacts,
    })
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    // Synchronize a real filesystem change between backup and install. The
    // bridge still performs every I/O operation and decides its own outcome.
    type Change = fn(&Path, &Path);
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
        static OCCUPY_WRITE: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        if let Some(change) = CHANGE.take() {
            change(stage, target);
        }
    }

    pub(super) fn before_last_write(path: &Path) {
        if OCCUPY_WRITE.take() {
            fs::write(path, "not ours").unwrap();
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rerun(change: Change, blocked: Option<&str>) {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fluid_rollback",
        ));
        let mut spec = FluidSimBridgeSpec::smoke_plume("plume");
        let mut db = AssetDb::new();
        let first = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "unchanged").unwrap();
        spec.steps += 1;
        CHANGE.set(Some(change));
        let error = run_fluid_sim_bridge(&spec, &root.0, &mut db)
            .err()
            .expect("publication overwrote a late occupant");
        assert!(CHANGE.take().is_none(), "did not reach last install");
        assert!(matches!(error, FluidSimBridgeError::Io { .. }));
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"unchanged");

        let mut retained = None;
        for art in &first.artifacts {
            let original = &old.get_by_uri(&art.uri).unwrap().payload;
            if Some(art.role) == blocked {
                let occupant = if art.path.is_dir() {
                    art.path.join("mine")
                } else {
                    art.path.clone()
                };
                assert_eq!(fs::read(occupant).unwrap(), b"foreign");
                let recovery = fs::read_dir(&root.0)
                    .unwrap()
                    .map(Result::unwrap)
                    .map(|entry| {
                        entry
                            .path()
                            .join(".previous")
                            .join(art.path.file_name().unwrap())
                    })
                    .find(|path| path.is_file())
                    .unwrap_or_else(|| panic!("lost previous {} after {error}", art.file));
                assert!(fs::read(&recovery).unwrap().as_slice() == original.as_slice());
                assert!(
                    error.to_string().contains(&recovery.display().to_string()),
                    "{error}"
                );
                fs::rename(&art.path, root.0.join("moved")).unwrap();
                retained = Some(recovery);
            } else {
                assert!(
                    fs::read(&art.path).unwrap().as_slice() == original.as_slice(),
                    "{}",
                    art.file
                );
            }
        }
        if blocked.is_none() {
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
        let retry = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.metrics_json, first.metrics_json);
        assert_eq!(retry.steps_executed, spec.steps);
        for art in &retry.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        if let Some(recovery) = retained {
            let art = first.artifact(blocked.unwrap()).unwrap();
            assert!(
                fs::read(recovery).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn interrupted_manifest_restore_retains_and_reports_the_backup() {
        rerun(
            |_, target| {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn regular_file_arriving_after_backup_is_preserved() {
        rerun(
            |_, target| {
                fs::write(target, "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn changed_metrics_json_survives_rollback_of_a_failed_manifest_install() {
        rerun(
            |stage, target| {
                fs::write(
                    target.parent().unwrap().join("fluid_metrics.json"),
                    "foreign",
                )
                .unwrap();
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            Some("metrics_json"),
        );
    }

    #[test]
    fn missing_last_staged_member_restores_every_original() {
        rerun(
            |stage, target| {
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            None,
        );
    }

    #[cfg(unix)]
    #[test]
    fn denied_final_install_and_restore_report_all_originals() {
        use std::os::unix::fs::PermissionsExt;

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fluid_rollback",
        ));
        let mut spec = FluidSimBridgeSpec::smoke_plume("plume");
        let mut db = AssetDb::new();
        let first = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let permissions = first.out_dir.metadata().unwrap().permissions();
        spec.steps += 1;
        CHANGE.set(Some(|_, target| {
            fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let failed = run_fluid_sim_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&first.out_dir, permissions).unwrap();
        let error = failed
            .err()
            .expect("final install succeeded under a read-only directory")
            .to_string();
        assert!(CHANGE.take().is_none());
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        let previous = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous"))
            .find(|path| path.is_dir())
            .expect("failed restorations lost their backups");
        let retry = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.metrics_json, retry.metrics_json);
        for art in &first.artifacts {
            let backup = previous.join(art.path.file_name().unwrap());
            assert!(error.contains(&backup.display().to_string()), "{error}");
            assert!(
                fs::read(backup).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn foreign_entry_in_previous_survives_cleanup_and_retry() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fluid_rollback",
        ));
        let mut spec = FluidSimBridgeSpec::smoke_plume("plume");
        let mut db = AssetDb::new();
        run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        CHANGE.set(Some(|stage, _| {
            fs::write(stage.join(".previous/other"), "independent").unwrap();
        }));
        let second = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert!(CHANGE.take().is_none());
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous/other"))
            .find(|path| path.is_file())
            .expect("cleanup removed an unrelated file");
        assert_eq!(fs::read(&other).unwrap(), b"independent");
        let changed = second.artifact("metrics_json").unwrap();
        assert_eq!(
            fs::read_to_string(&changed.path).unwrap(),
            second.metrics_json
        );
        assert_eq!(
            db.get(changed.asset_id).unwrap().payload.as_slice(),
            second.metrics_json.as_bytes()
        );
        let retry = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.manifest_json, retry.manifest_json);
        assert_eq!(fs::read(&other).unwrap(), b"independent");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_failure_after_publication_reports_the_stage_and_adopts_assets() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        const CHILD: &str = "FORGE_TEST_FLUID_ROLLBACK_CLEANUP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!(
                        "{}::cleanup_failure_after_publication_reports_the_stage_and_adopts_assets",
                        module_path!().split_once("::").unwrap().1
                    ),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&child.stderr);
            assert!(child.status.success(), "{stderr}");
            assert!(
                stderr.contains("cleanup") && stderr.contains(".plume.fluid-staging-"),
                "{stderr}"
            );
            return;
        }

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fluid_rollback",
        ));
        let mut spec = FluidSimBridgeSpec::smoke_plume("plume");
        let mut db = AssetDb::new();
        let first = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        let permissions = root.0.metadata().unwrap().permissions();
        CHANGE.set(Some(|stage, _| {
            fs::set_permissions(stage.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let result = run_fluid_sim_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&root.0, permissions).unwrap();
        let second = result.unwrap();
        assert!(CHANGE.take().is_none());
        assert_eq!(
            fs::read_dir(&root.0).unwrap().count(),
            2,
            "staging removal must really fail"
        );
        assert_ne!(first.metrics_json, second.metrics_json);
        for art in &second.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        let retry = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.metrics_json, retry.metrics_json);
    }

    #[test]
    fn occupied_final_staged_write_preserves_all_outputs_and_foreign_bytes() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fluid_rollback",
        ));
        let mut spec = FluidSimBridgeSpec::smoke_plume("plume");
        let mut db = AssetDb::new();
        let first = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        spec.steps += 1;
        OCCUPY_WRITE.set(true);
        let error = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap_err();
        assert!(!OCCUPY_WRITE.take());
        assert!(db.records().eq(old.records()));
        for art in &first.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == old.get(art.asset_id).unwrap().payload.as_slice(),
                "{}",
                art.file
            );
        }
        let name = first
            .artifact("manifest")
            .unwrap()
            .path
            .file_name()
            .unwrap();
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|entry| *entry != first.out_dir)
            .expect("removed another writer's file")
            .join(name);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
        assert!(
            error.to_string().contains(&other.display().to_string()),
            "{error}"
        );
        let retry = run_fluid_sim_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.metrics_json, retry.metrics_json);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
    }
}
