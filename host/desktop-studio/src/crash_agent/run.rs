//! Headless runs and reading the CSV they write.

use super::scenario::{self, Loaded};
use super::{
    finish_params, json_f64, object, read_text, sha256_hex, take_bool, take_f64, take_string,
    take_u32, AgentError, MAX_CSV_INLINE, MAX_FILE_BYTES, MAX_OUTPUT_STEPS,
};
use crash_sim::{
    events_text, fracture_events_text, run_body_report, run_checked_with_contact, step_count,
    to_csv, to_csv_with_broken, BreakEvent, Config, FractureEvent, Sample, CSV_HEADER,
    CSV_HEADER_BROKEN,
};
use super::json_compat::{json, Map, Value};
use std::path::Path;

pub(crate) fn sim_run(params: &Value, root: &Path) -> Result<Value, AgentError> {
    let mut map = object(params)?;
    let loaded = scenario::take_scenario(&mut map, root)?;
    let include_csv = take_bool(&mut map, "include_csv")?.unwrap_or(false);
    let include_events = take_bool(&mut map, "include_events")?.unwrap_or(false);
    let cfg = config_from(&mut map, matches!(loaded, Loaded::Cube))?;
    finish_params(&map)?;
    if cfg.dt.is_finite() && cfg.dt > 0.0 && cfg.duration.is_finite() {
        let steps = step_count(&cfg);
        if steps > MAX_OUTPUT_STEPS {
            return Err(AgentError::params(format!(
                "this run is {steps} output steps; the agent limit is {MAX_OUTPUT_STEPS}"
            )));
        }
    }
    match loaded {
        Loaded::Cube => {
            let (samples, contact, result) = run_checked_with_contact(&cfg);
            finish_run(
                "cube",
                false,
                &samples,
                contact,
                &[],
                &[],
                result,
                include_csv,
                include_events,
            )
        }
        Loaded::Body { body, source, .. } => {
            let report = run_body_report(&cfg, &body);
            finish_run(
                source,
                true,
                &report.samples,
                report.first_contact_s,
                &report.breaks,
                &report.fractures,
                report.result,
                include_csv,
                include_events,
            )
        }
    }
}

pub(crate) fn results_read(params: &Value, root: &Path) -> Result<Value, AgentError> {
    let mut map = object(params)?;
    let csv_inline = take_string(&mut map, "csv")?;
    let path = take_string(&mut map, "path")?;
    finish_params(&map)?;
    let (text, source) = match (csv_inline, path) {
        (Some(text), None) => (text, "csv"),
        (None, Some(rel)) => {
            if !rel.ends_with(".csv") || rel.ends_with(".pulse.csv") {
                return Err(AgentError::params(
                    "path must be a result CSV ending in .csv (a .pulse.csv is a reference pulse)",
                ));
            }
            (read_text(root, &rel, MAX_FILE_BYTES)?, "path")
        }
        _ => {
            return Err(AgentError::params("give exactly one of csv or path"));
        }
    };
    let table = parse_csv(&text)?;
    let mut summary = summarise(&table.rows, &text, table.broken)?;
    super::json_compat::set(&mut summary, "source", Value::String(source.into()));
    super::json_compat::set(&mut summary, "first_contact_known", Value::Bool(false));
    Ok(summary)
}

fn config_from(map: &mut Map<String, Value>, cube: bool) -> Result<Config, AgentError> {
    if !cube {
        for key in ["drop_height", "no_tilt"] {
            if map.contains_key(key) {
                return Err(AgentError::params(format!(
                    "{key} applies to the builtin cube only"
                )));
            }
        }
    }
    let base = Config::default();
    let duration = take_f64(map, "duration")?.unwrap_or(base.duration);
    let dt = take_f64(map, "dt")?.unwrap_or(base.dt);
    let substeps = take_u32(map, "substeps")?.unwrap_or(base.substeps);
    let gravity = take_f64(map, "gravity")?.unwrap_or(base.gravity);
    let drop_height = take_f64(map, "drop_height")?.unwrap_or(base.drop_height);
    let tilt = match take_bool(map, "no_tilt")? {
        Some(true) => false,
        Some(false) | None => base.tilt,
    };
    Ok(Config {
        duration,
        dt,
        substeps,
        drop_height,
        tilt,
        edge: base.edge,
        gravity,
    })
}

#[allow(clippy::too_many_arguments)]
fn finish_run(
    source: &str,
    body: bool,
    samples: &[Sample],
    contact: Option<f64>,
    breaks: &[BreakEvent],
    fractures: &[FractureEvent],
    result: Result<(), String>,
    include_csv: bool,
    include_events: bool,
) -> Result<Value, AgentError> {
    if samples.is_empty() {
        return Err(match result {
            Err(reason) => AgentError::params(reason),
            Ok(()) => AgentError::refused("the run produced no samples"),
        });
    }
    let csv = if body {
        to_csv_with_broken(samples)
    } else {
        to_csv(samples)
    };
    let mut summary = summarise(samples, &csv, body)?;
    super::json_compat::set(&mut summary, "source", Value::String(source.into()));
    super::json_compat::set(&mut summary, "solver", Value::String("symplectic-euler".into()));
    super::json_compat::set(&mut summary, "first_contact_known", Value::Bool(true));
    super::json_compat::set(&mut summary, "first_contact_s", match contact {
        Some(t) => json_f64(t)?,
        None => Value::Null,
    });
    super::json_compat::set(&mut summary, "break_count", crate::crash_agent::json_compat::IntoJson::into_json(breaks.len()));
    super::json_compat::set(&mut summary, "fracture_count", crate::crash_agent::json_compat::IntoJson::into_json(fractures.len()));
    if include_events {
        let events = format!("{}{}", events_text(breaks), fracture_events_text(fractures));
        if events.len() <= MAX_CSV_INLINE {
            super::json_compat::set(&mut summary, "events", Value::String(events));
        } else {
            super::json_compat::set(&mut summary, "events_omitted", Value::Bool(true));
        }
    }
    attach_csv(&mut summary, &csv, include_csv);
    match result {
        Ok(()) => {
            super::json_compat::set(&mut summary, "ok", Value::Bool(true));
            super::json_compat::set(&mut summary, "finished", Value::Bool(true));
            Ok(summary)
        }
        Err(reason) => {
            super::json_compat::set(&mut summary, "ok", Value::Bool(false));
            super::json_compat::set(&mut summary, "finished", Value::Bool(false));
            let mut err = AgentError::refused(reason);
            err.data = Some(summary);
            Err(err)
        }
    }
}

fn summarise(samples: &[Sample], csv: &str, broken_column: bool) -> Result<Value, AgentError> {
    let Some(last) = samples.last() else {
        return Err(AgentError::refused("the run produced no samples"));
    };
    let mut peak_i = 0usize;
    let mut min_y = f64::INFINITY;
    for (i, sample) in samples.iter().enumerate() {
        if sample.max_beam_strain > samples[peak_i].max_beam_strain {
            peak_i = i;
        }
        min_y = min_y.min(sample.min_y);
    }
    let out = json!({
        "rows": samples.len(),
        "header": if broken_column { CSV_HEADER_BROKEN } else { CSV_HEADER },
        "final": sample_json(last)?,
        "peak_strain": {
            "t": json_f64(samples[peak_i].t)?,
            "value": json_f64(samples[peak_i].max_beam_strain)?,
        },
        "min_min_y": json_f64(min_y)?,
        "csv_sha256": sha256_hex(csv.as_bytes()),
        "csv_bytes": csv.len(),
    });
    Ok(out)
}

pub(crate) struct ParsedCsv {
    pub broken: bool,
    pub rows: Vec<Sample>,
}

pub(crate) fn parse_owned_csv(text: &str) -> Result<ParsedCsv, AgentError> {
    let table = parse_csv(text)?;
    Ok(ParsedCsv {
        broken: table.broken,
        rows: table.rows,
    })
}

fn sample_json(sample: &Sample) -> Result<Value, AgentError> {
    Ok(json!({
        "t": json_f64(sample.t)?,
        "min_y": json_f64(sample.min_y)?,
        "center_y": json_f64(sample.center_y)?,
        "max_beam_strain": json_f64(sample.max_beam_strain)?,
        "broken_beams": sample.broken_beams,
    }))
}

fn attach_csv(summary: &mut Value, csv: &str, include: bool) {
    if !include {
        return;
    }
    if csv.len() <= MAX_CSV_INLINE {
        super::json_compat::set(summary, "csv", Value::String(csv.into()));
    } else {
        super::json_compat::set(summary, "csv_omitted", Value::Bool(true));
    }
}

struct Table {
    broken: bool,
    rows: Vec<Sample>,
}

fn parse_csv(text: &str) -> Result<Table, AgentError> {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or("");
    let broken = match header {
        CSV_HEADER => false,
        CSV_HEADER_BROKEN => true,
        _ => {
            return Err(AgentError::params(format!(
                "CSV header must be `{}` or `{}`",
                CSV_HEADER,
                CSV_HEADER_BROKEN
            )));
        }
    };
    let width = if broken { 5 } else { 4 };
    let mut rows = Vec::new();
    let mut previous_t: Option<f64> = None;
    for (index, line) in lines.enumerate() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() != width {
            return Err(AgentError::params(format!(
                "CSV line {}: expected {width} fields, found {}",
                index + 2,
                fields.len()
            )));
        }
        let number = |field: &str, name: &str| -> Result<f64, AgentError> {
            let value: f64 = field.parse().map_err(|_| {
                AgentError::params(format!("CSV line {}: {name} is not a number", index + 2))
            })?;
            if !value.is_finite() {
                return Err(AgentError::params(format!(
                    "CSV line {}: {name} is not finite",
                    index + 2
                )));
            }
            Ok(value)
        };
        let t = number(fields[0], "t")?;
        if let Some(prev) = previous_t {
            if t <= prev {
                return Err(AgentError::params(format!(
                    "CSV line {}: time does not increase",
                    index + 2
                )));
            }
        }
        previous_t = Some(t);
        let broken_beams = if broken {
            fields[4].parse::<usize>().map_err(|_| {
                AgentError::params(format!(
                    "CSV line {}: broken_beams is not an integer",
                    index + 2
                ))
            })?
        } else {
            0
        };
        rows.push(Sample {
            t,
            min_y: number(fields[1], "min_y")?,
            center_y: number(fields[2], "center_y")?,
            max_beam_strain: number(fields[3], "max_beam_strain")?,
            broken_beams,
        });
        if rows.len() > MAX_OUTPUT_STEPS as usize + 1 {
            return Err(AgentError::params(format!(
                "CSV has more than {} rows",
                MAX_OUTPUT_STEPS + 1
            )));
        }
    }
    if rows.is_empty() {
        return Err(AgentError::params("CSV has a header and no rows"));
    }
    Ok(Table { broken, rows })
}
