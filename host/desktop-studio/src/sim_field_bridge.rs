//! Parameterized CFD and multiphysics field studies rendered to heatmap PNGs.
//!
//! [`run_field_study`] solves a real 2D scalar field with either
//! `cfd::MacCavity` (lid-driven cavity velocity magnitude) or
//! `multiphysics::ThermalBox` (thermo-elastic box temperature slice), computes
//! field statistics and bilinear point probes, renders a color-mapped RGBA8
//! heatmap, encodes it with `mediaio::export_rgba_png_bytes`, and publishes the
//! PNG, a deterministic JSON report and a CSV probe table into an
//! `asset_db::AssetDb` under `sim://field_study/<name>/...`.
//!
//! Every input is validated before any solver runs, and nothing is published
//! unless every artifact was produced. Repeated runs with the same inputs give
//! byte-identical artifacts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use asset_db::{AssetDb, AssetId, AssetKind};
use cfd::{CfdConfig, MacCavity};
use fem::FemConfig;
use multiphysics::{AxialRestraint, MultiPhysicsConfig, ThermalBox};

/// Smallest accepted CFD cavity grid (cells per side). `MacCavity` needs at least 4.
pub const CFD_MIN_GRID: usize = 4;
/// Largest accepted CFD cavity grid (cells per side), keeping studies interactive.
pub const CFD_MAX_GRID: usize = 96;
/// Largest accepted Reynolds number for the explicit cavity solver.
pub const CFD_MAX_REYNOLDS: f64 = 10_000.0;
/// Largest accepted number of explicit projection steps.
pub const CFD_MAX_STEPS: usize = 10_000;
/// Smallest accepted thermal box grid (cells per in-plane side).
pub const THERMAL_MIN_GRID: usize = 2;
/// Largest accepted thermal box grid. `5 * n * n * THERMAL_CELLS_Z` stays under
/// the `ThermalBox` element limit of 8192.
pub const THERMAL_MAX_GRID: usize = 24;
/// Cells through the thickness of the thermal box.
pub const THERMAL_CELLS_Z: usize = 2;
/// Largest accepted boundary temperature in Kelvin.
pub const THERMAL_MAX_TEMP_K: f64 = 5_000.0;
/// Edge length in pixels of the square heatmap image.
pub const HEATMAP_SIZE: u32 = 256;
/// Longest accepted study name or probe label, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Most probes accepted per study.
pub const MAX_PROBES: usize = 256;

/// Thermal box size in metres: square in x-y so the heatmap keeps its aspect ratio.
const THERMAL_BOX_SIZE_M: [f64; 3] = [0.2, 0.2, 0.05];
/// Fraction of the advective CFL limit used per CFD step.
const CFD_ADVECTIVE_SAFETY: f64 = 0.5;
/// Fraction of the explicit diffusive limit used per CFD step.
const CFD_DIFFUSIVE_SAFETY: f64 = 0.4;
/// Upper bound on the CFD time step.
const CFD_MAX_DT: f64 = 0.01;

/// A parameterized field study.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FieldStudyKind {
    /// Lid-driven cavity on a `grid_n x grid_n` staggered MAC grid with unit lid
    /// speed. The field is cell-centered velocity magnitude.
    CfdCavity {
        grid_n: usize,
        reynolds: f64,
        steps: usize,
    },
    /// Steel box with `x = 0` held at `hot_temp_k` and `x = L` at `cold_temp_k`,
    /// insulated elsewhere, with both ends axially restrained. The field is the
    /// vertex temperature on the plane `z = slice_z * thickness`.
    ThermalElastic {
        grid_n: usize,
        hot_temp_k: f64,
        cold_temp_k: f64,
        slice_z: f64,
    },
}

impl FieldStudyKind {
    /// Stable identifier used in reports and metadata.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::CfdCavity { .. } => "cfd_cavity",
            Self::ThermalElastic { .. } => "thermal_elastic",
        }
    }

    /// Physical quantity of the produced field.
    pub const fn quantity(&self) -> &'static str {
        match self {
            Self::CfdCavity { .. } => "velocity_magnitude",
            Self::ThermalElastic { .. } => "temperature",
        }
    }

    /// Unit of the produced field.
    pub const fn unit(&self) -> &'static str {
        match self {
            Self::CfdCavity { .. } => "lid_speed",
            Self::ThermalElastic { .. } => "K",
        }
    }

    /// Fails closed on any out-of-range or non-finite parameter.
    pub fn validate(&self) -> Result<(), String> {
        match *self {
            Self::CfdCavity {
                grid_n,
                reynolds,
                steps,
            } => {
                if !(CFD_MIN_GRID..=CFD_MAX_GRID).contains(&grid_n) {
                    return Err(format!(
                        "cfd grid_n {grid_n} outside {CFD_MIN_GRID}..={CFD_MAX_GRID}"
                    ));
                }
                if !reynolds.is_finite() || reynolds <= 0.0 || reynolds > CFD_MAX_REYNOLDS {
                    return Err(format!(
                        "cfd reynolds {reynolds} must be finite and in (0, {CFD_MAX_REYNOLDS}]"
                    ));
                }
                if steps == 0 || steps > CFD_MAX_STEPS {
                    return Err(format!("cfd steps {steps} outside 1..={CFD_MAX_STEPS}"));
                }
            }
            Self::ThermalElastic {
                grid_n,
                hot_temp_k,
                cold_temp_k,
                slice_z,
            } => {
                if !(THERMAL_MIN_GRID..=THERMAL_MAX_GRID).contains(&grid_n) {
                    return Err(format!(
                        "thermal grid_n {grid_n} outside {THERMAL_MIN_GRID}..={THERMAL_MAX_GRID}"
                    ));
                }
                for (label, t) in [("hot_temp_k", hot_temp_k), ("cold_temp_k", cold_temp_k)] {
                    if !t.is_finite() || t <= 0.0 || t > THERMAL_MAX_TEMP_K {
                        return Err(format!(
                            "thermal {label} {t} must be finite and in (0, {THERMAL_MAX_TEMP_K}]"
                        ));
                    }
                }
                // Both are finite here, so `<=` also rejects equal temperatures.
                if hot_temp_k <= cold_temp_k {
                    return Err(format!(
                        "thermal hot_temp_k {hot_temp_k} must exceed cold_temp_k {cold_temp_k}"
                    ));
                }
                if !(0.0..=1.0).contains(&slice_z) {
                    return Err(format!("thermal slice_z {slice_z} outside 0.0..=1.0"));
                }
            }
        }
        Ok(())
    }
}

/// Deterministic pure-Rust colormaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colormap {
    Viridis,
    Inferno,
    CoolWarm,
}

const VIRIDIS_STOPS: [[u8; 3]; 9] = [
    [68, 1, 84],
    [71, 44, 122],
    [59, 81, 139],
    [44, 113, 142],
    [33, 144, 141],
    [39, 173, 129],
    [92, 200, 99],
    [170, 220, 50],
    [253, 231, 37],
];

const INFERNO_STOPS: [[u8; 3]; 9] = [
    [0, 0, 4],
    [31, 12, 72],
    [85, 15, 109],
    [136, 34, 106],
    [186, 54, 85],
    [227, 89, 51],
    [249, 140, 10],
    [249, 201, 50],
    [252, 255, 164],
];

const COOLWARM_STOPS: [[u8; 3]; 9] = [
    [59, 76, 192],
    [98, 130, 234],
    [141, 176, 254],
    [184, 208, 249],
    [221, 221, 221],
    [245, 196, 173],
    [244, 154, 123],
    [222, 96, 77],
    [180, 4, 38],
];

impl Colormap {
    /// Stable identifier used in reports and metadata.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Viridis => "viridis",
            Self::Inferno => "inferno",
            Self::CoolWarm => "coolwarm",
        }
    }

    const fn stops(self) -> &'static [[u8; 3]; 9] {
        match self {
            Self::Viridis => &VIRIDIS_STOPS,
            Self::Inferno => &INFERNO_STOPS,
            Self::CoolWarm => &COOLWARM_STOPS,
        }
    }

    /// Maps `t` in `0.0..=1.0` to an opaque RGBA8 color by piecewise-linear
    /// interpolation between nine fixed stops. Out-of-range `t` is clamped and
    /// NaN maps to the low end.
    pub fn map(self, t: f64) -> [u8; 4] {
        let stops = self.stops();
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        let segments = (stops.len() - 1) as f64;
        let pos = t * segments;
        let lo = (pos.floor() as usize).min(stops.len() - 2);
        let frac = pos - lo as f64;
        let (a, b) = (stops[lo], stops[lo + 1]);
        let mix = |c: usize| {
            let v = f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * frac;
            v.round().clamp(0.0, 255.0) as u8
        };
        [mix(0), mix(1), mix(2), 255]
    }
}

/// A named point probe in normalized domain coordinates (`u` along x, `v`
/// along y, both in `0.0..=1.0`, origin at the bottom-left corner).
#[derive(Debug, Clone, PartialEq)]
pub struct FieldProbe {
    pub label: String,
    pub u: f64,
    pub v: f64,
}

/// A probe evaluated against the solved field.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeSample {
    pub label: String,
    pub u: f64,
    pub v: f64,
    pub value: f64,
}

/// Where the samples of a [`ScalarField2d`] sit in the unit square.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleLayout {
    /// Sample `(i, j)` sits at `((i + 0.5) / nx, (j + 0.5) / ny)`. Probes
    /// outside the outer sample centers clamp to the nearest edge samples.
    CellCentered,
    /// Sample `(i, j)` sits at `(i / (nx - 1), j / (ny - 1))`.
    NodeCentered,
}

/// A solved 2D scalar field, row-major with `j = 0` at the bottom (`v = 0`).
#[derive(Debug, Clone, PartialEq)]
pub struct ScalarField2d {
    pub nx: usize,
    pub ny: usize,
    pub layout: SampleLayout,
    pub values: Vec<f64>,
}

impl ScalarField2d {
    fn new(nx: usize, ny: usize, layout: SampleLayout, values: Vec<f64>) -> Result<Self, String> {
        if nx < 2 || ny < 2 || nx.checked_mul(ny) != Some(values.len()) {
            return Err(format!(
                "field shape {nx}x{ny} does not match {} samples",
                values.len()
            ));
        }
        Ok(Self {
            nx,
            ny,
            layout,
            values,
        })
    }

    /// Sample at grid index `(i, j)`.
    pub fn at(&self, i: usize, j: usize) -> f64 {
        self.values[j * self.nx + i]
    }

    /// Normalized position of grid sample `(i, j)`.
    pub fn sample_position(&self, i: usize, j: usize) -> (f64, f64) {
        match self.layout {
            SampleLayout::CellCentered => (
                (i as f64 + 0.5) / self.nx as f64,
                (j as f64 + 0.5) / self.ny as f64,
            ),
            SampleLayout::NodeCentered => (
                i as f64 / (self.nx - 1) as f64,
                j as f64 / (self.ny - 1) as f64,
            ),
        }
    }

    fn grid_coord(&self, t: f64, n: usize) -> f64 {
        let g = match self.layout {
            SampleLayout::CellCentered => t * n as f64 - 0.5,
            SampleLayout::NodeCentered => t * (n - 1) as f64,
        };
        g.clamp(0.0, (n - 1) as f64)
    }

    /// Bilinear interpolation at normalized `(u, v)` in `0.0..=1.0`.
    pub fn bilinear(&self, u: f64, v: f64) -> f64 {
        let gx = self.grid_coord(u, self.nx);
        let gy = self.grid_coord(v, self.ny);
        let i0 = (gx.floor() as usize).min(self.nx - 2);
        let j0 = (gy.floor() as usize).min(self.ny - 2);
        let fx = gx - i0 as f64;
        let fy = gy - j0 as f64;
        let bottom = self.at(i0, j0) * (1.0 - fx) + self.at(i0 + 1, j0) * fx;
        let top = self.at(i0, j0 + 1) * (1.0 - fx) + self.at(i0 + 1, j0 + 1) * fx;
        bottom * (1.0 - fy) + top * fy
    }
}

/// Summary statistics over every field sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldStats {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    /// Discrete L2 norm `sqrt(sum(value^2))` over all samples.
    pub l2_norm: f64,
}

/// Solver diagnostics recorded alongside the field.
#[derive(Debug, Clone, PartialEq)]
pub enum SolverDiagnostics {
    Cfd {
        steps: usize,
        simulated_time: f64,
        max_divergence: f64,
    },
    Thermal {
        heat_in_w: [f64; 2],
        max_von_mises_pa: f64,
    },
}

/// Everything produced and published by one field study.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldStudyOutput {
    pub name: String,
    pub kind: FieldStudyKind,
    pub colormap: Colormap,
    pub field: ScalarField2d,
    pub stats: FieldStats,
    pub probes: Vec<ProbeSample>,
    pub diagnostics: SolverDiagnostics,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub png_bytes: Vec<u8>,
    pub report_json: String,
    pub probes_csv: String,
    pub png_uri: String,
    pub report_uri: String,
    pub csv_uri: String,
    pub png_id: AssetId,
    pub report_id: AssetId,
    pub csv_id: AssetId,
}

/// AssetDb URI prefix for a study name.
pub fn study_uri_prefix(name: &str) -> String {
    format!("sim://field_study/{name}")
}

fn validate_ident(what: &str, s: &str) -> Result<(), String> {
    if s.is_empty() || s.len() > MAX_NAME_LEN {
        return Err(format!("{what} must be 1..={MAX_NAME_LEN} bytes"));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        || s.starts_with('.')
    {
        return Err(format!(
            "{what} '{s}' may only use ASCII letters, digits, '_', '-' and '.', and may not start with '.'"
        ));
    }
    Ok(())
}

fn validate_probes(probes: &[FieldProbe]) -> Result<(), String> {
    if probes.len() > MAX_PROBES {
        return Err(format!("at most {MAX_PROBES} probes are accepted"));
    }
    let mut seen = BTreeSet::new();
    for p in probes {
        validate_ident("probe label", &p.label)?;
        if !seen.insert(p.label.as_str()) {
            return Err(format!("duplicate probe label '{}'", p.label));
        }
        for (axis, c) in [("u", p.u), ("v", p.v)] {
            if !(0.0..=1.0).contains(&c) {
                return Err(format!("probe '{}' {axis}={c} outside 0.0..=1.0", p.label));
            }
        }
    }
    Ok(())
}

/// Runs a field study and publishes its artifacts into `db`.
///
/// Fails closed, publishing nothing, on invalid parameters, probe coordinates
/// or labels, solver failure, non-finite values or a constant field.
pub fn run_field_study(
    name: &str,
    kind: &FieldStudyKind,
    colormap: Colormap,
    probes: &[FieldProbe],
    db: &mut AssetDb,
) -> Result<FieldStudyOutput, String> {
    validate_ident("study name", name)?;
    kind.validate()?;
    validate_probes(probes)?;

    let (field, diagnostics) = match *kind {
        FieldStudyKind::CfdCavity {
            grid_n,
            reynolds,
            steps,
        } => solve_cfd(grid_n, reynolds, steps)?,
        FieldStudyKind::ThermalElastic {
            grid_n,
            hot_temp_k,
            cold_temp_k,
            slice_z,
        } => solve_thermal(grid_n, hot_temp_k, cold_temp_k, slice_z)?,
    };

    let stats = field_stats(&field)?;
    let samples: Vec<ProbeSample> = probes
        .iter()
        .map(|p| ProbeSample {
            label: p.label.clone(),
            u: p.u,
            v: p.v,
            value: field.bilinear(p.u, p.v),
        })
        .collect();
    if let Some(bad) = samples.iter().find(|s| !s.value.is_finite()) {
        return Err(format!(
            "probe '{}' evaluated to non-finite value",
            bad.label
        ));
    }

    let (width, height) = (HEATMAP_SIZE, HEATMAP_SIZE);
    let rgba = render_heatmap(&field, &stats, colormap, width, height);
    let png_bytes = mediaio::export_rgba_png_bytes(width, height, &rgba)?;
    let probes_csv = probes_csv(&samples);
    let report_json = report_json(
        name,
        kind,
        colormap,
        &field,
        &stats,
        &samples,
        &diagnostics,
        (width, height),
        &png_bytes,
    );

    let prefix = study_uri_prefix(name);
    let png_uri = format!("{prefix}/heatmap.png");
    let report_uri = format!("{prefix}/report.json");
    let csv_uri = format!("{prefix}/probes.csv");

    let meta = |format: &str| {
        let mut m = BTreeMap::new();
        m.insert("format".to_string(), format.to_string());
        m.insert("study".to_string(), name.to_string());
        m.insert("study_kind".to_string(), kind.id().to_string());
        m.insert("quantity".to_string(), kind.quantity().to_string());
        m.insert("colormap".to_string(), colormap.id().to_string());
        m
    };
    let mut png_meta = meta("png");
    png_meta.insert("width".to_string(), width.to_string());
    png_meta.insert("height".to_string(), height.to_string());
    let png_id = db.upsert(
        png_uri.clone(),
        AssetKind::Texture,
        png_bytes.clone(),
        png_meta,
    );
    let report_id = db.upsert(
        report_uri.clone(),
        AssetKind::Generic,
        report_json.clone().into_bytes(),
        meta("json"),
    );
    let csv_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        probes_csv.clone().into_bytes(),
        meta("csv"),
    );

    Ok(FieldStudyOutput {
        name: name.to_string(),
        kind: *kind,
        colormap,
        field,
        stats,
        probes: samples,
        diagnostics,
        width,
        height,
        rgba,
        png_bytes,
        report_json,
        probes_csv,
        png_uri,
        report_uri,
        csv_uri,
        png_id,
        report_id,
        csv_id,
    })
}

fn cfd_config() -> Result<CfdConfig, String> {
    CfdConfig::parse_toml_str(include_str!("../../../domains/sim/cfd/broadsword.toml"))
        .map_err(|e| format!("cfd config: {e}"))
}

/// Largest stable explicit step for the current cavity state.
fn cfd_stable_dt(cavity: &MacCavity) -> f64 {
    let speed = |f: &[f64]| f.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    let max_u = speed(&cavity.u).max(cavity.u_lid);
    let max_v = speed(&cavity.v);
    let advective = CFD_ADVECTIVE_SAFETY / (max_u / cavity.dx + max_v / cavity.dy);
    let nu = cavity.u_lid * cavity.lx / cavity.re;
    let diffusive =
        CFD_DIFFUSIVE_SAFETY / (2.0 * nu * (cavity.dx.recip().powi(2) + cavity.dy.recip().powi(2)));
    advective.min(diffusive).min(CFD_MAX_DT)
}

fn solve_cfd(
    grid_n: usize,
    reynolds: f64,
    steps: usize,
) -> Result<(ScalarField2d, SolverDiagnostics), String> {
    let cfg = cfd_config()?;
    let div_tol = cfg.div_tol.min(1e-5);
    let mut cavity = MacCavity::new(grid_n, grid_n, 1.0, 1.0, reynolds, 1.0, cfg.max_grid)
        .map_err(|e| format!("cfd setup: {e}"))?;
    let mut max_divergence = 0.0_f64;
    let mut simulated_time = 0.0_f64;
    for step in 0..steps {
        let dt = cfd_stable_dt(&cavity);
        if !dt.is_finite() || dt <= 0.0 {
            return Err(format!("cfd step {step}: no stable time step"));
        }
        // Retry from the last accepted state with more pressure sweeps, as
        // the cavity benchmark does during startup.
        let mut accepted = None;
        for multiplier in [1_usize, 2, 4, 8, 16] {
            let sweeps = cfg
                .pressure_iters
                .checked_mul(multiplier)
                .ok_or("cfd pressure iteration overflow")?;
            let mut candidate = cavity.clone();
            let div = candidate
                .step(dt, sweeps, cfg.sor_omega)
                .map_err(|e| format!("cfd step {step}: {e}"))?;
            if div.is_finite() && div <= div_tol {
                accepted = Some((candidate, div));
                break;
            }
        }
        let (next, div) = accepted.ok_or_else(|| {
            format!("cfd step {step}: pressure projection did not reach div_tol {div_tol:.1e}")
        })?;
        max_divergence = max_divergence.max(div);
        simulated_time += dt;
        cavity = next;
    }

    let (nx, ny) = (cavity.nx, cavity.ny);
    let mut values = Vec::with_capacity(nx * ny);
    for j in 0..ny {
        for i in 0..nx {
            let uc = 0.5 * (cavity.u[j * (nx + 1) + i] + cavity.u[j * (nx + 1) + i + 1]);
            let vc = 0.5 * (cavity.v[j * nx + i] + cavity.v[(j + 1) * nx + i]);
            values.push(uc.hypot(vc));
        }
    }
    let field = ScalarField2d::new(nx, ny, SampleLayout::CellCentered, values)?;
    Ok((
        field,
        SolverDiagnostics::Cfd {
            steps,
            simulated_time,
            max_divergence,
        },
    ))
}

fn solve_thermal(
    grid_n: usize,
    hot_temp_k: f64,
    cold_temp_k: f64,
    slice_z: f64,
) -> Result<(ScalarField2d, SolverDiagnostics), String> {
    let fem_cfg = FemConfig {
        max_config_bytes: 65_536,
        max_dofs: 65_536,
        cg_max_iters: 5_000,
        cg_tol: 1e-10,
        deflection_tol_rel: 0.01,
        modal_tol_rel: 0.02,
        run_id: "sim-field-bridge-thermal-fem".to_string(),
        artifact_subdir: "sim-field-bridge".to_string(),
    };
    let mp_cfg = MultiPhysicsConfig {
        max_config_bytes: 65_536,
        max_elems: 8_192,
        poisson_tol: 1e-6,
        thermal_tol: 1e-6,
        bimetallic_tol_rel: 0.01,
        run_id: "sim-field-bridge-thermal-mp".to_string(),
        artifact_subdir: "sim-field-bridge".to_string(),
    };
    let (nx, ny, nz) = (grid_n, grid_n, THERMAL_CELLS_Z);
    let spec = ThermalBox {
        size_m: THERMAL_BOX_SIZE_M,
        cells: [nx, ny, nz],
        conductivity_w_m_k: 45.0,
        heat_source_w_m3: 0.0,
        end_k: [hot_temp_k, cold_temp_k],
        reference_k: cold_temp_k,
        young_pa: 200e9,
        poisson: 0.30,
        alpha_per_k: 12e-6,
        restraint: AxialRestraint::BothEnds,
    };
    let study = spec
        .solve(&fem_cfg, &mp_cfg)
        .map_err(|e| format!("thermal solve: {e}"))?;

    // Linear vertices are ordered `(k * (ny + 1) + j) * (nx + 1) + i`.
    // Interpolate linearly between the two vertex layers around the slice.
    let layer = slice_z * nz as f64;
    let k0 = (layer.floor() as usize).min(nz - 1);
    let fz = layer - k0 as f64;
    let vertex = |i: usize, j: usize, k: usize| -> Result<f64, String> {
        let idx = (k * (ny + 1) + j) * (nx + 1) + i;
        study
            .temperatures_k
            .get(idx)
            .copied()
            .ok_or_else(|| format!("thermal vertex {idx} out of range"))
    };
    let mut values = Vec::with_capacity((nx + 1) * (ny + 1));
    for j in 0..=ny {
        for i in 0..=nx {
            let lo = vertex(i, j, k0)?;
            let hi = vertex(i, j, k0 + 1)?;
            values.push(lo * (1.0 - fz) + hi * fz);
        }
    }
    let field = ScalarField2d::new(nx + 1, ny + 1, SampleLayout::NodeCentered, values)?;
    Ok((
        field,
        SolverDiagnostics::Thermal {
            heat_in_w: study.heat_in_w,
            max_von_mises_pa: study.mechanics.max_von_mises_pa,
        },
    ))
}

fn field_stats(field: &ScalarField2d) -> Result<FieldStats, String> {
    if let Some(pos) = field.values.iter().position(|v| !v.is_finite()) {
        return Err(format!("field sample {pos} is not finite"));
    }
    let min = field.values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = field
        .values
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    if max <= min {
        return Err(format!(
            "field is constant ({min}); refusing a blank heatmap"
        ));
    }
    let n = field.values.len() as f64;
    let mean = field.values.iter().sum::<f64>() / n;
    let l2_norm = field.values.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !mean.is_finite() || !l2_norm.is_finite() {
        return Err("field statistics overflowed".to_string());
    }
    Ok(FieldStats {
        min,
        max,
        mean,
        l2_norm,
    })
}

/// Renders the field into an RGBA8 image. Row 0 is the top of the domain.
/// Pixel `(col, row)` bilinearly samples `u = col / (w - 1)`,
/// `v = 1 - row / (h - 1)`, so the outer pixels lie on the domain boundary.
fn render_heatmap(
    field: &ScalarField2d,
    stats: &FieldStats,
    colormap: Colormap,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let span = stats.max - stats.min;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        let v = 1.0 - row as f64 / (h - 1) as f64;
        for col in 0..w {
            let u = col as f64 / (w - 1) as f64;
            let t = (field.bilinear(u, v) - stats.min) / span;
            rgba.extend_from_slice(&colormap.map(t));
        }
    }
    rgba
}

/// Shortest round-trip scientific notation: deterministic and lossless.
fn fmt_f64(v: f64) -> String {
    format!("{v:e}")
}

fn probes_csv(samples: &[ProbeSample]) -> String {
    let mut out = String::from("label,u,v,value\n");
    for s in samples {
        let _ = writeln!(
            out,
            "{},{},{},{}",
            s.label,
            fmt_f64(s.u),
            fmt_f64(s.v),
            fmt_f64(s.value)
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn report_json(
    name: &str,
    kind: &FieldStudyKind,
    colormap: Colormap,
    field: &ScalarField2d,
    stats: &FieldStats,
    samples: &[ProbeSample],
    diagnostics: &SolverDiagnostics,
    (width, height): (u32, u32),
    png_bytes: &[u8],
) -> String {
    // Names and labels are validated to `[A-Za-z0-9_.-]`, so they need no escaping.
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": \"forge.sim_field_study.v1\",");
    let _ = writeln!(o, "  \"name\": \"{name}\",");
    let _ = writeln!(o, "  \"kind\": \"{}\",", kind.id());
    let params = match *kind {
        FieldStudyKind::CfdCavity {
            grid_n,
            reynolds,
            steps,
        } => format!(
            "{{\"grid_n\": {grid_n}, \"reynolds\": {}, \"steps\": {steps}}}",
            fmt_f64(reynolds)
        ),
        FieldStudyKind::ThermalElastic {
            grid_n,
            hot_temp_k,
            cold_temp_k,
            slice_z,
        } => format!(
            "{{\"grid_n\": {grid_n}, \"hot_temp_k\": {}, \"cold_temp_k\": {}, \"slice_z\": {}}}",
            fmt_f64(hot_temp_k),
            fmt_f64(cold_temp_k),
            fmt_f64(slice_z)
        ),
    };
    let _ = writeln!(o, "  \"params\": {params},");
    let _ = writeln!(o, "  \"quantity\": \"{}\",", kind.quantity());
    let _ = writeln!(o, "  \"unit\": \"{}\",", kind.unit());
    let layout = match field.layout {
        SampleLayout::CellCentered => "cell_centered",
        SampleLayout::NodeCentered => "node_centered",
    };
    let _ = writeln!(
        o,
        "  \"field\": {{\"nx\": {}, \"ny\": {}, \"layout\": \"{layout}\"}},",
        field.nx, field.ny
    );
    let _ = writeln!(
        o,
        "  \"stats\": {{\"min\": {}, \"max\": {}, \"mean\": {}, \"l2_norm\": {}}},",
        fmt_f64(stats.min),
        fmt_f64(stats.max),
        fmt_f64(stats.mean),
        fmt_f64(stats.l2_norm)
    );
    let diag = match diagnostics {
        SolverDiagnostics::Cfd {
            steps,
            simulated_time,
            max_divergence,
        } => format!(
            "{{\"solver\": \"cfd::MacCavity\", \"steps\": {steps}, \"simulated_time\": {}, \"max_divergence\": {}}}",
            fmt_f64(*simulated_time),
            fmt_f64(*max_divergence)
        ),
        SolverDiagnostics::Thermal {
            heat_in_w,
            max_von_mises_pa,
        } => format!(
            "{{\"solver\": \"multiphysics::ThermalBox\", \"heat_in_w\": [{}, {}], \"max_von_mises_pa\": {}}}",
            fmt_f64(heat_in_w[0]),
            fmt_f64(heat_in_w[1]),
            fmt_f64(*max_von_mises_pa)
        ),
    };
    let _ = writeln!(o, "  \"solver\": {diag},");
    let _ = writeln!(
        o,
        "  \"heatmap\": {{\"width\": {width}, \"height\": {height}, \"colormap\": \"{}\", \"png_bytes\": {}, \"png_fnv1a64\": \"{:016x}\"}},",
        colormap.id(),
        png_bytes.len(),
        asset_db::fnv1a_64(png_bytes)
    );
    o.push_str("  \"probes\": [");
    for (n, s) in samples.iter().enumerate() {
        let sep = if n == 0 { "\n" } else { ",\n" };
        let _ = write!(
            o,
            "{sep}    {{\"label\": \"{}\", \"u\": {}, \"v\": {}, \"value\": {}}}",
            s.label,
            fmt_f64(s.u),
            fmt_f64(s.v),
            fmt_f64(s.value)
        );
    }
    o.push_str(if samples.is_empty() { "]\n" } else { "\n  ]\n" });
    o.push_str("}\n");
    o
}
