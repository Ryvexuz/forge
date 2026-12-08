#![allow(dead_code)]
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use fluids::config::{
    FluidsConfig, INITIAL_MAX_CONFIG_BYTES, open_safe_under_root, parse_strict_f64,
    parse_strict_usize, reject_non_lf_line_breaks, split_comment_outside_quotes,
};
use fluids::harness::FluidsError;

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn load_crate_config() -> Result<FluidsConfig, FluidsError> {
    FluidsConfig::load_from_crate_dir(&crate_dir())
}

pub fn read_safe_utf8(root: &Path, rel: &str, max_bytes: usize) -> Result<String, FluidsError> {
    let file = open_safe_under_root(root, rel)?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| FluidsError::io(root.join(rel).display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(FluidsError::resource_limit(format!(
            "`{rel}` exceeds {max_bytes} bytes"
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| FluidsError::invalid_settings(format!("`{rel}` is not valid UTF-8")))
}

#[derive(Debug, Clone)]
pub struct RitterSample {
    pub t: f64,
    pub x: f64,
    pub h: f64,
    pub x_tail: f64,
    pub x_front: f64,
}

#[derive(Debug, Clone)]
pub struct RitterFixture {
    pub schema: usize,
    pub case_name: String,
    pub g: f64,
    pub h0: f64,
    pub x0: f64,
    pub lx: f64,
    pub ly: f64,
    pub samples: Vec<RitterSample>,
}

#[derive(Debug, Clone)]
pub struct TankCase {
    pub schema: usize,
    pub case_name: String,
    pub units: String,
    pub boundaries: String,
    pub lx: f64,
    pub ly: f64,
    pub fluid_x_min: f64,
    pub fluid_x_max: f64,
    pub fluid_y_min: f64,
    pub fluid_y_max: f64,
    pub gravity: f64,
    pub rho0: f64,
    pub spacing: f64,
    pub dt: f64,
    pub steps: usize,
    pub expected_initial_volume: f64,
    pub expected_initial_mass: f64,
}

#[derive(Debug, Clone)]
pub struct AdvectionSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub phi: f64,
}

#[derive(Debug, Clone)]
pub struct AdvectionFixture {
    pub schema: usize,
    pub case_name: String,
    pub omega: f64,
    pub xc0: f64,
    pub yc0: f64,
    pub sigma: f64,
    pub samples: Vec<AdvectionSample>,
}

#[derive(Debug, Clone)]
pub struct PlumeCase {
    pub schema: usize,
    pub case_name: String,
    pub units: String,
    pub boundaries: String,
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub spacing: f64,
    pub dt: f64,
    pub steps: usize,
    pub source_cx: f64,
    pub source_cy: f64,
    pub source_cz: f64,
    pub source_radius: f64,
    pub emission_rate: f64,
    pub source_temperature: f64,
    pub ambient_temperature: f64,
    pub buoyancy_alpha: f64,
    pub buoyancy_beta: f64,
    pub open_top: bool,
}

#[derive(Debug, Clone)]
pub struct SlabCase {
    pub case_id: String,
    pub ray_origin: [f64; 3],
    pub ray_dir: [f64; 3],
    pub box_min: [f64; 3],
    pub box_max: [f64; 3],
    pub path_length: f64,
    pub rho: f64,
    pub sigma: f64,
    pub expected_transmittance: f64,
    pub expected_radiance: f64,
}

#[derive(Debug, Clone)]
pub struct SlabFixture {
    pub schema: usize,
    pub case_name: String,
    pub cases: Vec<SlabCase>,
}

#[derive(Debug, Clone)]
pub struct FireCase {
    pub schema: usize,
    pub case_name: String,
    pub units: String,
    pub boundaries: String,
    pub ambient_temp: f64,
    pub ignition_temp: f64,
    pub burn_rate: f64,
    pub heat_release: f64,
    pub soot_yield: f64,
    pub single_cell_fuel0: f64,
    pub single_cell_temp0: f64,
    pub single_cell_dt: f64,
    pub expected_d_fuel: f64,
    pub expected_fuel1: f64,
    pub expected_temp1: f64,
    pub expected_soot1: f64,
    pub zero_fuel_expected_d_fuel: f64,
    pub zero_fuel_expected_temp1: f64,
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub spacing: f64,
    pub dt: f64,
    pub steps: usize,
    pub source_cx: f64,
    pub source_cy: f64,
    pub source_cz: f64,
    pub source_radius: f64,
    pub buoyancy_alpha: f64,
    pub buoyancy_beta: f64,
    pub open_top: bool,
}

#[derive(Debug, Clone)]
pub struct FixtureInventory {
    pub ritter: RitterFixture,
    pub tank: TankCase,
    pub advection: AdvectionFixture,
    pub plume: PlumeCase,
    pub slab: SlabFixture,
    pub fire: FireCase,
}

#[derive(Debug, Clone)]
pub struct InMemoryFixtures {
    pub suite_md: String,
    pub ritter_csv: String,
    pub tank_case: String,
    pub advection_csv: String,
    pub plume_case: String,
    pub slab_csv: String,
    pub fire_case: String,
}

impl InMemoryFixtures {
    pub fn load_from_disk(crate_root: &Path, config: &FluidsConfig) -> Result<Self, FluidsError> {
        let suite_md = read_safe_utf8(crate_root, "reference/SUITE.md", config.max_config_bytes)?;
        let fdir = &config.fixture_dir;
        Ok(Self {
            suite_md,
            ritter_csv: read_safe_utf8(crate_root, &format!("{fdir}/ritter.csv"), config.max_config_bytes)?,
            tank_case: read_safe_utf8(crate_root, &format!("{fdir}/tank.case"), config.max_config_bytes)?,
            advection_csv: read_safe_utf8(crate_root, &format!("{fdir}/advection.csv"), config.max_config_bytes)?,
            plume_case: read_safe_utf8(crate_root, &format!("{fdir}/plume.case"), config.max_config_bytes)?,
            slab_csv: read_safe_utf8(crate_root, &format!("{fdir}/slab.csv"), config.max_config_bytes)?,
            fire_case: read_safe_utf8(crate_root, &format!("{fdir}/fire.case"), config.max_config_bytes)?,
        })
    }

    pub fn validate(&self, config: &FluidsConfig) -> Result<FixtureInventory, FluidsError> {
        validate_suite_md(&self.suite_md)?;
        let ritter = parse_ritter_csv(&self.ritter_csv, config)?;
        let tank = parse_tank_case(&self.tank_case, config)?;
        let advection = parse_advection_csv(&self.advection_csv)?;
        let plume = parse_plume_case(&self.plume_case, config)?;
        let slab = parse_slab_csv(&self.slab_csv)?;
        let fire = parse_fire_case(&self.fire_case, config)?;

        for name in [
            &ritter.case_name,
            &tank.case_name,
            &advection.case_name,
            &plume.case_name,
            &slab.case_name,
            &fire.case_name,
        ] {
            if !self.suite_md.contains(name.as_str()) {
                return Err(FluidsError::incomplete_artifact(format!(
                    "reference/SUITE.md missing documented case `{name}`"
                )));
            }
        }

        Ok(FixtureInventory {
            ritter,
            tank,
            advection,
            plume,
            slab,
            fire,
        })
    }
}

pub fn validate_suite_md(suite_md: &str) -> Result<(), FluidsError> {
    reject_non_lf_line_breaks(suite_md)?;
    if suite_md.trim().is_empty() {
        return Err(FluidsError::incomplete_artifact("reference/SUITE.md is empty"));
    }
    let required_tokens = [
        "ritter.csv",
        "tank.case",
        "advection.csv",
        "plume.case",
        "slab.csv",
        "fire.case",
        "ritter_dam_break",
        "closed_tank_equilibrium",
        "rotational_gaussian_advection",
        "buoyant_smoke_plume",
        "beer_lambert_slab",
        "toy_combustion_fire",
        "Provenance & Licence",
        "front_rel_tol",
        "height_l1_tol",
        "mass_rel_tol",
        "divergence_tol",
        "residual_tol",
        "advection_tol",
        "image_tol",
    ];
    for tok in required_tokens {
        if !suite_md.contains(tok) {
            return Err(FluidsError::incomplete_artifact(format!(
                "reference/SUITE.md missing required section/entry `{tok}`"
            )));
        }
    }
    Ok(())
}

struct CsvTable<'a> {
    meta: BTreeMap<String, String>,
    header: &'a str,
    rows: Vec<&'a str>,
}

fn parse_csv_metadata_and_rows<'a>(
    input: &'a str,
    fixture_name: &str,
) -> Result<CsvTable<'a>, FluidsError> {
    if input.is_empty() {
        return Err(FluidsError::incomplete_artifact(format!(
            "{fixture_name}: empty fixture"
        )));
    }
    reject_non_lf_line_breaks(input)?;
    let mut meta = BTreeMap::new();
    let mut header: Option<&'a str> = None;
    let mut rows = Vec::new();
    for (idx, line) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            if let Some((k, v)) = comment.trim().split_once('=') {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if meta.contains_key(&key) {
                    return Err(FluidsError::invalid_settings(format!(
                        "{fixture_name} line {line_num}: duplicate metadata `{key}`"
                    )));
                }
                meta.insert(key, val);
            }
            continue;
        }
        if header.is_none() {
            header = Some(trimmed);
        } else {
            rows.push(trimmed);
        }
    }
    let header = header.ok_or_else(|| {
        FluidsError::incomplete_artifact(format!("{fixture_name}: missing CSV header"))
    })?;
    if rows.is_empty() {
        return Err(FluidsError::incomplete_artifact(format!(
            "{fixture_name}: zero data rows"
        )));
    }
    Ok(CsvTable { meta, header, rows })
}

fn parse_case_kv(
    input: &str,
    fixture_name: &str,
    required_keys: &[&str],
) -> Result<BTreeMap<String, String>, FluidsError> {
    if input.is_empty() {
        return Err(FluidsError::incomplete_artifact(format!(
            "{fixture_name}: empty case file"
        )));
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(FluidsError::resource_limit(format!(
            "{fixture_name}: exceeds {INITIAL_MAX_CONFIG_BYTES} bytes"
        )));
    }
    reject_non_lf_line_breaks(input)?;
    let mut map = BTreeMap::new();
    for (idx, line) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let stripped = split_comment_outside_quotes(line, line_num)?;
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((rk, rv)) = trimmed.split_once('=') else {
            return Err(FluidsError::invalid_settings(format!(
                "{fixture_name} line {line_num}: expected `key = value`"
            )));
        };
        let key = rk.trim();
        let val = rv.trim();
        if !required_keys.contains(&key) {
            return Err(FluidsError::invalid_settings(format!(
                "{fixture_name} line {line_num}: unknown key `{key}`"
            )));
        }
        if map.contains_key(key) {
            return Err(FluidsError::invalid_settings(format!(
                "{fixture_name} line {line_num}: duplicate key `{key}`"
            )));
        }
        map.insert(key.to_string(), val.to_string());
    }
    for &req in required_keys {
        if !map.contains_key(req) {
            return Err(FluidsError::incomplete_artifact(format!(
                "{fixture_name}: missing required key `{req}`"
            )));
        }
    }
    Ok(map)
}

fn unquote_case(raw: &str, fixture_name: &str, field: &str) -> Result<String, FluidsError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(FluidsError::invalid_settings(format!(
            "{fixture_name}: `{field}` must be double-quoted, got `{raw}`"
        )));
    }
    Ok(raw[1..raw.len() - 1].to_string())
}

fn case_f64(
    map: &BTreeMap<String, String>,
    fixture_name: &str,
    field: &str,
) -> Result<f64, FluidsError> {
    let s = unquote_case(map.get(field).unwrap(), fixture_name, field)?;
    parse_strict_f64(&s, &format!("{fixture_name}.{field}"))
}

fn case_bool(
    map: &BTreeMap<String, String>,
    fixture_name: &str,
    field: &str,
) -> Result<bool, FluidsError> {
    match map.get(field).unwrap().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(FluidsError::invalid_settings(format!(
            "{fixture_name}: `{field}` expected boolean, got `{other}`"
        ))),
    }
}

pub fn parse_ritter_csv(input: &str, config: &FluidsConfig) -> Result<RitterFixture, FluidsError> {
    let CsvTable { meta, header, rows } = parse_csv_metadata_and_rows(input, "ritter.csv")?;
    let schema = parse_strict_usize(
        meta.get("schema")
            .ok_or_else(|| FluidsError::incomplete_artifact("ritter.csv: missing schema"))?,
        "ritter.schema",
    )?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "ritter.csv: unsupported schema {schema}"
        )));
    }
    let case_name = meta
        .get("case")
        .ok_or_else(|| FluidsError::incomplete_artifact("ritter.csv: missing case"))?
        .clone();
    if header != "t,x,h,x_tail,x_front" {
        return Err(FluidsError::unsupported_format(format!(
            "ritter.csv: unexpected header `{header}`"
        )));
    }
    for req in ["units", "boundaries", "g", "h0", "x0", "lx", "ly"] {
        if !meta.contains_key(req) {
            return Err(FluidsError::incomplete_artifact(format!(
                "ritter.csv: missing metadata `{req}`"
            )));
        }
    }
    let g = parse_strict_f64(&meta["g"], "ritter.g")?;
    let h0 = parse_strict_f64(&meta["h0"], "ritter.h0")?;
    let x0 = parse_strict_f64(&meta["x0"], "ritter.x0")?;
    let lx = parse_strict_f64(&meta["lx"], "ritter.lx")?;
    let ly = parse_strict_f64(&meta["ly"], "ritter.ly")?;

    let mut samples = Vec::with_capacity(rows.len());
    let mut seen_times = BTreeSet::new();
    for (idx, row) in rows.iter().enumerate() {
        let cols: Vec<_> = row.split(',').collect();
        if cols.len() != 5 {
            return Err(FluidsError::incomplete_artifact(format!(
                "ritter_dam_break row {}: expected 5 columns, got {}",
                idx + 1,
                cols.len()
            )));
        }
        let t = parse_strict_f64(cols[0], "ritter.t")?;
        let x = parse_strict_f64(cols[1], "ritter.x")?;
        let h = parse_strict_f64(cols[2], "ritter.h")?;
        let x_tail = parse_strict_f64(cols[3], "ritter.x_tail")?;
        let x_front = parse_strict_f64(cols[4], "ritter.x_front")?;
        if t <= 0.0 || x < 0.0 || x > lx || h < 0.0 || h > ly {
            return Err(FluidsError::out_of_band(
                "ritter_dam_break",
                format!("row {} sample out of domain bounds", idx + 1),
            ));
        }
        seen_times.insert(t.to_bits());
        samples.push(RitterSample {
            t,
            x,
            h,
            x_tail,
            x_front,
        });
    }

    for &required_t in &config.sample_times {
        if !seen_times.contains(&required_t.to_bits()) {
            return Err(FluidsError::incomplete_artifact(format!(
                "ritter_dam_break: missing scheduled sample time {required_t}"
            )));
        }
    }

    Ok(RitterFixture {
        schema,
        case_name,
        g,
        h0,
        x0,
        lx,
        ly,
        samples,
    })
}

pub fn parse_tank_case(input: &str, config: &FluidsConfig) -> Result<TankCase, FluidsError> {
    let required = [
        "schema",
        "case_name",
        "units",
        "boundaries",
        "lx",
        "ly",
        "fluid_x_min",
        "fluid_x_max",
        "fluid_y_min",
        "fluid_y_max",
        "gravity",
        "rho0",
        "spacing",
        "dt",
        "steps",
        "expected_initial_volume",
        "expected_initial_mass",
    ];
    let map = parse_case_kv(input, "tank.case", &required)?;
    let schema = parse_strict_usize(&map["schema"], "tank.schema")?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "tank.case: unsupported schema {schema}"
        )));
    }
    let case_name = unquote_case(&map["case_name"], "tank.case", "case_name")?;
    let units = unquote_case(&map["units"], "tank.case", "units")?;
    let boundaries = unquote_case(&map["boundaries"], "tank.case", "boundaries")?;
    let lx = case_f64(&map, "tank.case", "lx")?;
    let ly = case_f64(&map, "tank.case", "ly")?;
    let fluid_x_min = case_f64(&map, "tank.case", "fluid_x_min")?;
    let fluid_x_max = case_f64(&map, "tank.case", "fluid_x_max")?;
    let fluid_y_min = case_f64(&map, "tank.case", "fluid_y_min")?;
    let fluid_y_max = case_f64(&map, "tank.case", "fluid_y_max")?;
    let gravity = case_f64(&map, "tank.case", "gravity")?;
    let rho0 = case_f64(&map, "tank.case", "rho0")?;
    let spacing = case_f64(&map, "tank.case", "spacing")?;
    let dt = case_f64(&map, "tank.case", "dt")?;
    let steps = parse_strict_usize(&map["steps"], "tank.steps")?;
    let expected_initial_volume = case_f64(&map, "tank.case", "expected_initial_volume")?;
    let expected_initial_mass = case_f64(&map, "tank.case", "expected_initial_mass")?;

    config.validate_spacing(spacing)?;
    config.validate_dt(dt)?;
    config.validate_density(rho0)?;
    if steps == 0 {
        return Err(FluidsError::out_of_band("tank.case", "steps must be > 0"));
    }

    Ok(TankCase {
        schema,
        case_name,
        units,
        boundaries,
        lx,
        ly,
        fluid_x_min,
        fluid_x_max,
        fluid_y_min,
        fluid_y_max,
        gravity,
        rho0,
        spacing,
        dt,
        steps,
        expected_initial_volume,
        expected_initial_mass,
    })
}

pub fn parse_advection_csv(input: &str) -> Result<AdvectionFixture, FluidsError> {
    let CsvTable { meta, header, rows } = parse_csv_metadata_and_rows(input, "advection.csv")?;
    let schema = parse_strict_usize(
        meta.get("schema")
            .ok_or_else(|| FluidsError::incomplete_artifact("advection.csv: missing schema"))?,
        "advection.schema",
    )?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "advection.csv: unsupported schema {schema}"
        )));
    }
    let case_name = meta
        .get("case")
        .ok_or_else(|| FluidsError::incomplete_artifact("advection.csv: missing case"))?
        .clone();
    if header != "t,x,y,phi" {
        return Err(FluidsError::unsupported_format(format!(
            "advection.csv: unexpected header `{header}`"
        )));
    }
    for req in ["units", "boundaries", "omega", "xc0", "yc0", "sigma"] {
        if !meta.contains_key(req) {
            return Err(FluidsError::incomplete_artifact(format!(
                "advection.csv: missing metadata `{req}`"
            )));
        }
    }
    let omega = parse_strict_f64(&meta["omega"], "advection.omega")?;
    let xc0 = parse_strict_f64(&meta["xc0"], "advection.xc0")?;
    let yc0 = parse_strict_f64(&meta["yc0"], "advection.yc0")?;
    let sigma = parse_strict_f64(&meta["sigma"], "advection.sigma")?;

    let mut samples = Vec::with_capacity(rows.len());
    let mut times = BTreeSet::new();
    for (idx, row) in rows.iter().enumerate() {
        let cols: Vec<_> = row.split(',').collect();
        if cols.len() != 4 {
            return Err(FluidsError::incomplete_artifact(format!(
                "rotational_gaussian_advection row {}: expected 4 columns",
                idx + 1
            )));
        }
        let t = parse_strict_f64(cols[0], "advection.t")?;
        let x = parse_strict_f64(cols[1], "advection.x")?;
        let y = parse_strict_f64(cols[2], "advection.y")?;
        let phi = parse_strict_f64(cols[3], "advection.phi")?;
        if t <= 0.0 || phi < 0.0 {
            return Err(FluidsError::out_of_band(
                "rotational_gaussian_advection",
                format!("row {} invalid values", idx + 1),
            ));
        }
        times.insert(t.to_bits());
        samples.push(AdvectionSample { t, x, y, phi });
    }
    if times.len() < 4 || samples.len() < 100 {
        return Err(FluidsError::incomplete_artifact(format!(
            "rotational_gaussian_advection: incomplete sample grid ({} rows across {} times)",
            samples.len(),
            times.len()
        )));
    }

    Ok(AdvectionFixture {
        schema,
        case_name,
        omega,
        xc0,
        yc0,
        sigma,
        samples,
    })
}

pub fn parse_plume_case(input: &str, config: &FluidsConfig) -> Result<PlumeCase, FluidsError> {
    let required = [
        "schema",
        "case_name",
        "units",
        "boundaries",
        "nx",
        "ny",
        "nz",
        "spacing",
        "dt",
        "steps",
        "source_cx",
        "source_cy",
        "source_cz",
        "source_radius",
        "emission_rate",
        "source_temperature",
        "ambient_temperature",
        "buoyancy_alpha",
        "buoyancy_beta",
        "open_top",
    ];
    let map = parse_case_kv(input, "plume.case", &required)?;
    let schema = parse_strict_usize(&map["schema"], "plume.schema")?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "plume.case: unsupported schema {schema}"
        )));
    }
    let case_name = unquote_case(&map["case_name"], "plume.case", "case_name")?;
    let units = unquote_case(&map["units"], "plume.case", "units")?;
    let boundaries = unquote_case(&map["boundaries"], "plume.case", "boundaries")?;
    let nx = parse_strict_usize(&map["nx"], "plume.nx")?;
    let ny = parse_strict_usize(&map["ny"], "plume.ny")?;
    let nz = parse_strict_usize(&map["nz"], "plume.nz")?;
    let _ = config.validate_grid_dims(nx, ny, nz)?;
    let spacing = case_f64(&map, "plume.case", "spacing")?;
    let dt = case_f64(&map, "plume.case", "dt")?;
    let steps = parse_strict_usize(&map["steps"], "plume.steps")?;
    config.validate_spacing(spacing)?;
    config.validate_dt(dt)?;
    if steps == 0 {
        return Err(FluidsError::out_of_band("plume.case", "steps must be > 0"));
    }
    let source_cx = case_f64(&map, "plume.case", "source_cx")?;
    let source_cy = case_f64(&map, "plume.case", "source_cy")?;
    let source_cz = case_f64(&map, "plume.case", "source_cz")?;
    let source_radius = case_f64(&map, "plume.case", "source_radius")?;
    let emission_rate = case_f64(&map, "plume.case", "emission_rate")?;
    let source_temperature = case_f64(&map, "plume.case", "source_temperature")?;
    let ambient_temperature = case_f64(&map, "plume.case", "ambient_temperature")?;
    let buoyancy_alpha = case_f64(&map, "plume.case", "buoyancy_alpha")?;
    let buoyancy_beta = case_f64(&map, "plume.case", "buoyancy_beta")?;
    let open_top = case_bool(&map, "plume.case", "open_top")?;

    config.validate_temperature(source_temperature, ambient_temperature)?;

    Ok(PlumeCase {
        schema,
        case_name,
        units,
        boundaries,
        nx,
        ny,
        nz,
        spacing,
        dt,
        steps,
        source_cx,
        source_cy,
        source_cz,
        source_radius,
        emission_rate,
        source_temperature,
        ambient_temperature,
        buoyancy_alpha,
        buoyancy_beta,
        open_top,
    })
}

pub fn parse_slab_csv(input: &str) -> Result<SlabFixture, FluidsError> {
    let CsvTable { meta, header, rows } = parse_csv_metadata_and_rows(input, "slab.csv")?;
    let schema = parse_strict_usize(
        meta.get("schema")
            .ok_or_else(|| FluidsError::incomplete_artifact("slab.csv: missing schema"))?,
        "slab.schema",
    )?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "slab.csv: unsupported schema {schema}"
        )));
    }
    let case_name = meta
        .get("case")
        .ok_or_else(|| FluidsError::incomplete_artifact("slab.csv: missing case"))?
        .clone();
    if header != "case_id,ray_ox,ray_oy,ray_oz,ray_dx,ray_dy,ray_dz,box_min_x,box_min_y,box_min_z,box_max_x,box_max_y,box_max_z,path_length,rho,sigma,expected_transmittance,expected_radiance" {
        return Err(FluidsError::unsupported_format(format!(
            "slab.csv: unexpected header `{header}`"
        )));
    }
    for req in ["units", "boundaries"] {
        if !meta.contains_key(req) {
            return Err(FluidsError::incomplete_artifact(format!(
                "slab.csv: missing metadata `{req}`"
            )));
        }
    }

    let mut cases = Vec::with_capacity(rows.len());
    let mut ids = BTreeSet::new();
    for (idx, row) in rows.iter().enumerate() {
        let cols: Vec<_> = row.split(',').collect();
        if cols.len() != 18 {
            return Err(FluidsError::incomplete_artifact(format!(
                "beer_lambert_slab row {}: expected 18 columns",
                idx + 1
            )));
        }
        let case_id = cols[0].trim().to_string();
        if case_id.is_empty() || !ids.insert(case_id.clone()) {
            return Err(FluidsError::invalid_settings(format!(
                "beer_lambert_slab: invalid/duplicate case_id `{case_id}`"
            )));
        }
        let f = |c: usize, name: &str| parse_strict_f64(cols[c], name);
        cases.push(SlabCase {
            case_id,
            ray_origin: [f(1, "ox")?, f(2, "oy")?, f(3, "oz")?],
            ray_dir: [f(4, "dx")?, f(5, "dy")?, f(6, "dz")?],
            box_min: [f(7, "bminx")?, f(8, "bminy")?, f(9, "bminz")?],
            box_max: [f(10, "bmaxx")?, f(11, "bmaxy")?, f(12, "bmaxz")?],
            path_length: f(13, "path_length")?,
            rho: f(14, "rho")?,
            sigma: f(15, "sigma")?,
            expected_transmittance: f(16, "expected_transmittance")?,
            expected_radiance: f(17, "expected_radiance")?,
        });
    }

    for required_id in [
        "empty_miss",
        "empty_zero_density",
        "uniform_thin",
        "uniform_medium",
        "uniform_dense",
        "translated_hit",
    ] {
        if !ids.contains(required_id) {
            return Err(FluidsError::incomplete_artifact(format!(
                "beer_lambert_slab: missing required case `{required_id}`"
            )));
        }
    }

    Ok(SlabFixture {
        schema,
        case_name,
        cases,
    })
}

pub fn parse_fire_case(input: &str, config: &FluidsConfig) -> Result<FireCase, FluidsError> {
    let required = [
        "schema",
        "case_name",
        "units",
        "boundaries",
        "ambient_temp",
        "ignition_temp",
        "burn_rate",
        "heat_release",
        "soot_yield",
        "single_cell_fuel0",
        "single_cell_temp0",
        "single_cell_dt",
        "expected_d_fuel",
        "expected_fuel1",
        "expected_temp1",
        "expected_soot1",
        "zero_fuel_expected_d_fuel",
        "zero_fuel_expected_temp1",
        "nx",
        "ny",
        "nz",
        "spacing",
        "dt",
        "steps",
        "source_cx",
        "source_cy",
        "source_cz",
        "source_radius",
        "buoyancy_alpha",
        "buoyancy_beta",
        "open_top",
    ];
    let map = parse_case_kv(input, "fire.case", &required)?;
    let schema = parse_strict_usize(&map["schema"], "fire.schema")?;
    if schema != 1 {
        return Err(FluidsError::unsupported_format(format!(
            "fire.case: unsupported schema {schema}"
        )));
    }
    let case_name = unquote_case(&map["case_name"], "fire.case", "case_name")?;
    let units = unquote_case(&map["units"], "fire.case", "units")?;
    let boundaries = unquote_case(&map["boundaries"], "fire.case", "boundaries")?;
    let ambient_temp = case_f64(&map, "fire.case", "ambient_temp")?;
    let ignition_temp = case_f64(&map, "fire.case", "ignition_temp")?;
    let burn_rate = case_f64(&map, "fire.case", "burn_rate")?;
    let heat_release = case_f64(&map, "fire.case", "heat_release")?;
    let soot_yield = case_f64(&map, "fire.case", "soot_yield")?;
    let single_cell_fuel0 = case_f64(&map, "fire.case", "single_cell_fuel0")?;
    let single_cell_temp0 = case_f64(&map, "fire.case", "single_cell_temp0")?;
    let single_cell_dt = case_f64(&map, "fire.case", "single_cell_dt")?;
    let expected_d_fuel = case_f64(&map, "fire.case", "expected_d_fuel")?;
    let expected_fuel1 = case_f64(&map, "fire.case", "expected_fuel1")?;
    let expected_temp1 = case_f64(&map, "fire.case", "expected_temp1")?;
    let expected_soot1 = case_f64(&map, "fire.case", "expected_soot1")?;
    let zero_fuel_expected_d_fuel = case_f64(&map, "fire.case", "zero_fuel_expected_d_fuel")?;
    let zero_fuel_expected_temp1 = case_f64(&map, "fire.case", "zero_fuel_expected_temp1")?;
    let nx = parse_strict_usize(&map["nx"], "fire.nx")?;
    let ny = parse_strict_usize(&map["ny"], "fire.ny")?;
    let nz = parse_strict_usize(&map["nz"], "fire.nz")?;
    let _ = config.validate_grid_dims(nx, ny, nz)?;
    let spacing = case_f64(&map, "fire.case", "spacing")?;
    let dt = case_f64(&map, "fire.case", "dt")?;
    let steps = parse_strict_usize(&map["steps"], "fire.steps")?;
    let source_cx = case_f64(&map, "fire.case", "source_cx")?;
    let source_cy = case_f64(&map, "fire.case", "source_cy")?;
    let source_cz = case_f64(&map, "fire.case", "source_cz")?;
    let source_radius = case_f64(&map, "fire.case", "source_radius")?;
    let buoyancy_alpha = case_f64(&map, "fire.case", "buoyancy_alpha")?;
    let buoyancy_beta = case_f64(&map, "fire.case", "buoyancy_beta")?;
    let open_top = case_bool(&map, "fire.case", "open_top")?;

    config.validate_spacing(spacing)?;
    config.validate_dt(dt)?;
    config.validate_dt(single_cell_dt)?;
    config.validate_fuel(single_cell_fuel0)?;
    config.validate_temperature(expected_temp1, ambient_temp)?;
    if steps == 0 {
        return Err(FluidsError::out_of_band("fire.case", "steps must be > 0"));
    }

    Ok(FireCase {
        schema,
        case_name,
        units,
        boundaries,
        ambient_temp,
        ignition_temp,
        burn_rate,
        heat_release,
        soot_yield,
        single_cell_fuel0,
        single_cell_temp0,
        single_cell_dt,
        expected_d_fuel,
        expected_fuel1,
        expected_temp1,
        expected_soot1,
        zero_fuel_expected_d_fuel,
        zero_fuel_expected_temp1,
        nx,
        ny,
        nz,
        spacing,
        dt,
        steps,
        source_cx,
        source_cy,
        source_cz,
        source_radius,
        buoyancy_alpha,
        buoyancy_beta,
        open_top,
    })
}
