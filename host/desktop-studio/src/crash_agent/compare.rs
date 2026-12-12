//! Compare a pulse with reference data, and compare two result CSVs.
//!
//! Margins are whatever the caller sends. This file does not store the Stage 6
//! margins and it does not apply the pulse report's CFC filter. `filter` in the
//! result is always `"none"`. With no `margins` object the verdict is `unjudged`.

use super::run::parse_owned_csv;
use super::{
    finish_params, json_f64, object, read_text, take_f64, AgentError, MAX_FILE_BYTES,
    MAX_PULSE_SAMPLES,
};
use crash_sim::{pulse, reference};
use super::json_compat::{json, Map, Value};
use std::path::Path;

pub(crate) fn reference(params: &Value, root: &Path) -> Result<Value, AgentError> {
    let mut map = object(params)?;
    let sim_value = map
        .remove("sim")
        .ok_or_else(|| AgentError::params("sim is required"))?;
    let reference_path = take_string_required(&mut map, "reference")?;
    let resample_dt = take_f64(&mut map, "resample_dt")?;
    let duration_threshold = take_f64(&mut map, "duration_threshold")?;
    let v0_param = take_f64(&mut map, "v0_mps")?;
    let margins = map.remove("margins");
    finish_params(&map)?;

    if !reference_path.ends_with(".pulse.csv") {
        return Err(AgentError::params(
            "reference must be a path ending in .pulse.csv",
        ));
    }
    let reference_text = read_text(root, &reference_path, MAX_FILE_BYTES)?;
    let reference_pulse = series_from_pulse(
        reference::parse_pulse(&reference_text)
            .map_err(|e| AgentError::params(format!("reference pulse: {e}")))?,
    )?;
    let meta = load_meta(root, &reference_path)?;
    let sim_pulse = load_sim_pulse(&sim_value, root)?;
    let (sim_pulse, reference_pulse) = align(sim_pulse, reference_pulse, resample_dt)?;

    let v0 = match v0_param {
        Some(v) => Some(v),
        None => meta.as_ref().map(|m| m.speed_kmh / 3.6),
    };
    let sim_m = metrics(&sim_pulse, duration_threshold, v0)?;
    let ref_m = metrics(&reference_pulse, duration_threshold, v0)?;
    let gates = margin_map(margins)?;
    let rows = gate(&sim_m, &ref_m, &gates)?;
    let failed = rows
        .iter()
        .find(|row| row.gated && !row.ok)
        .map(|row| row.name);
    let verdict = if gates.is_empty() {
        "unjudged"
    } else if failed.is_some() {
        "fail"
    } else {
        "pass"
    };
    let mut out = json!({
        "filter": "none",
        "margin_source": if gates.is_empty() { "none" } else { "request" },
        "verdict": verdict,
        "failed": failed,
        "time_base": {
            "t0": json_f64(sim_pulse.t0)?,
            "dt": json_f64(sim_pulse.dt)?,
            "samples": sim_pulse.accel.len(),
        },
        "metrics": rows.iter().map(MetricRow::to_json).collect::<Result<Vec<_>, _>>()?,
    });
    if let Some(meta) = meta {
        super::json_compat::set(&mut out, "reference_meta", json!({
            "test": meta.test,
            "mass_kg": json_f64(meta.mass_kg)?,
            "speed_kmh": json_f64(meta.speed_kmh)?,
            "channel": meta.channel,
            "static_crush_m": match meta.static_crush_m {
                Some(v) => json_f64(v)?,
                None => Value::Null,
            },
        }));
        super::json_compat::set(&mut out, "static_crush_scored", Value::Bool(false));
    }
    Ok(out)
}

pub(crate) fn runs(params: &Value, root: &Path) -> Result<Value, AgentError> {
    let mut map = object(params)?;
    let left = map
        .remove("left")
        .ok_or_else(|| AgentError::params("left is required"))?;
    let right = map
        .remove("right")
        .ok_or_else(|| AgentError::params("right is required"))?;
    let tolerances = map.remove("tolerances");
    finish_params(&map)?;
    let left_text = csv_text(&left, root, "left")?;
    let right_text = csv_text(&right, root, "right")?;
    let identical = left_text == right_text;
    let left_table = parse_owned_csv(&left_text)?;
    let right_table = parse_owned_csv(&right_text)?;
    if left_table.broken != right_table.broken {
        return Ok(json!({
            "verdict": "fail",
            "reason": "the CSVs do not have the same header",
            "identical_text": identical,
        }));
    }
    let tols = match tolerances {
        None => None,
        Some(value) => Some(tolerance_map(&value)?),
    };
    if left_table.rows.len() != right_table.rows.len() {
        return Ok(json!({
            "verdict": "fail",
            "reason": "the CSVs do not have the same number of rows",
            "left_rows": left_table.rows.len(),
            "right_rows": right_table.rows.len(),
            "identical_text": identical,
        }));
    }
    let mut max_min_y = 0.0_f64;
    let mut max_center = 0.0_f64;
    let mut max_strain = 0.0_f64;
    let mut time_equal = true;
    let mut broken_equal = true;
    for (a, b) in left_table.rows.iter().zip(right_table.rows.iter()) {
        if a.t != b.t {
            time_equal = false;
        }
        if a.broken_beams != b.broken_beams {
            broken_equal = false;
        }
        max_min_y = max_min_y.max((a.min_y - b.min_y).abs());
        max_center = max_center.max((a.center_y - b.center_y).abs());
        max_strain = max_strain.max((a.max_beam_strain - b.max_beam_strain).abs());
    }
    let (verdict, reason) = judge_runs(
        identical,
        time_equal,
        broken_equal,
        max_min_y,
        max_center,
        max_strain,
        tols.as_ref(),
    );
    Ok(json!({
        "verdict": verdict,
        "reason": reason,
        "rows": left_table.rows.len(),
        "identical_text": identical,
        "time_equal": time_equal,
        "broken_beams_equal": broken_equal,
        "max_abs_error": {
            "min_y": json_f64(max_min_y)?,
            "center_y": json_f64(max_center)?,
            "max_beam_strain": json_f64(max_strain)?,
        },
    }))
}

fn judge_runs(
    identical: bool,
    time_equal: bool,
    broken_equal: bool,
    max_min_y: f64,
    max_center: f64,
    max_strain: f64,
    tols: Option<&Tolerances>,
) -> (&'static str, &'static str) {
    if !time_equal {
        return ("fail", "sample times differ");
    }
    if !broken_equal {
        return ("fail", "broken_beams differs");
    }
    let Some(tols) = tols else {
        return if identical {
            ("pass", "the CSV texts are identical")
        } else {
            ("fail", "the CSV texts differ and no tolerances were given")
        };
    };
    if max_min_y > tols.min_y {
        return ("fail", "min_y is outside the tolerance");
    }
    if max_center > tols.center_y {
        return ("fail", "center_y is outside the tolerance");
    }
    if max_strain > tols.max_beam_strain {
        return ("fail", "max_beam_strain is outside the tolerance");
    }
    ("pass", "every column is within the tolerance")
}

struct Tolerances {
    min_y: f64,
    center_y: f64,
    max_beam_strain: f64,
}

fn tolerance_map(value: &Value) -> Result<Tolerances, AgentError> {
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| AgentError::params("tolerances must be an object"))?;
    let min_y = take_f64(&mut map, "min_y")?
        .ok_or_else(|| AgentError::params("tolerances.min_y is required"))?;
    let center_y = take_f64(&mut map, "center_y")?
        .ok_or_else(|| AgentError::params("tolerances.center_y is required"))?;
    let max_beam_strain = take_f64(&mut map, "max_beam_strain")?
        .ok_or_else(|| AgentError::params("tolerances.max_beam_strain is required"))?;
    finish_params(&map)?;
    for (name, value) in [
        ("min_y", min_y),
        ("center_y", center_y),
        ("max_beam_strain", max_beam_strain),
    ] {
        if value < 0.0 {
            return Err(AgentError::params(format!(
                "tolerances.{name} must be >= 0"
            )));
        }
    }
    Ok(Tolerances {
        min_y,
        center_y,
        max_beam_strain,
    })
}

fn csv_text(value: &Value, root: &Path, side: &str) -> Result<String, AgentError> {
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| AgentError::params(format!("{side} must be an object")))?;
    let inline = super::take_string(&mut map, "csv")?;
    let path = super::take_string(&mut map, "path")?;
    finish_params(&map)?;
    match (inline, path) {
        (Some(text), None) => Ok(text),
        (None, Some(rel)) => {
            if !rel.ends_with(".csv") || rel.ends_with(".pulse.csv") {
                return Err(AgentError::params(format!(
                    "{side}.path must be a result CSV ending in .csv"
                )));
            }
            read_text(root, &rel, MAX_FILE_BYTES)
        }
        _ => Err(AgentError::params(format!(
            "{side} needs exactly one of csv or path"
        ))),
    }
}

fn take_string_required(map: &mut Map<String, Value>, key: &str) -> Result<String, AgentError> {
    super::take_string(map, key)?.ok_or_else(|| AgentError::params(format!("{key} is required")))
}

struct Series {
    t0: f64,
    dt: f64,
    accel: Vec<f64>,
}

fn load_sim_pulse(value: &Value, root: &Path) -> Result<Series, AgentError> {
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| AgentError::params("sim must be an object"))?;
    let path = super::take_string(&mut map, "path")?;
    let dt = super::take_f64(&mut map, "dt")?;
    let t0 = super::take_f64(&mut map, "t0")?;
    let accel = map.remove("accel");
    finish_params(&map)?;
    if path.is_some() && (dt.is_some() || t0.is_some() || accel.is_some()) {
        return Err(AgentError::params(
            "sim.path cannot be combined with dt, t0 or accel",
        ));
    }
    if let Some(rel) = path {
        if !rel.ends_with(".pulse.csv") {
            return Err(AgentError::params("sim.path must end in .pulse.csv"));
        }
        let text = read_text(root, &rel, MAX_FILE_BYTES)?;
        let pulse = reference::parse_pulse(&text)
            .map_err(|e| AgentError::params(format!("sim pulse: {e}")))?;
        return series_from_pulse(pulse);
    }
    let dt = dt.ok_or_else(|| AgentError::params("sim.dt is required when sim.path is absent"))?;
    let accel =
        accel.ok_or_else(|| AgentError::params("sim.accel is required when sim.path is absent"))?;
    let values = accel
        .as_array()
        .ok_or_else(|| AgentError::params("sim.accel must be an array"))?;
    if values.len() < reference::MIN_SAMPLES {
        return Err(AgentError::params(format!(
            "sim.accel needs at least {} samples",
            reference::MIN_SAMPLES
        )));
    }
    if values.len() > MAX_PULSE_SAMPLES {
        return Err(AgentError::params(format!(
            "sim.accel has {} samples; the limit is {MAX_PULSE_SAMPLES}",
            values.len()
        )));
    }
    let mut samples = Vec::with_capacity(values.len());
    for (i, value) in values.iter().enumerate() {
        let sample = value
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| AgentError::params(format!("sim.accel[{i}] must be a finite number")))?;
        samples.push(sample);
    }
    Ok(Series {
        t0: t0.unwrap_or(0.0),
        dt,
        accel: samples,
    })
}

fn series_from_pulse(pulse: reference::Pulse) -> Result<Series, AgentError> {
    if pulse.accel.len() > MAX_PULSE_SAMPLES {
        return Err(AgentError::params(format!(
            "pulse has {} samples; the limit is {MAX_PULSE_SAMPLES}",
            pulse.accel.len()
        )));
    }
    Ok(Series {
        t0: pulse.t0,
        dt: pulse.dt,
        accel: pulse.accel,
    })
}

fn load_meta(root: &Path, pulse_path: &str) -> Result<Option<reference::Meta>, AgentError> {
    let stem = pulse_path
        .strip_suffix(".pulse.csv")
        .ok_or_else(|| AgentError::params("reference must end in .pulse.csv"))?;
    let rel = format!("{stem}.meta");
    let path = super::resolve(root, &rel)?;
    if !path.exists() {
        return Ok(None);
    }
    let text = read_text(root, &rel, MAX_FILE_BYTES)?;
    reference::parse_meta(&text)
        .map(Some)
        .map_err(|e| AgentError::params(format!("reference meta: {e}")))
}

fn align(
    sim: Series,
    reference: Series,
    resample_dt: Option<f64>,
) -> Result<(Series, Series), AgentError> {
    let same = sim.dt == reference.dt
        && sim.t0 == reference.t0
        && sim.accel.len() == reference.accel.len();
    if resample_dt.is_none() {
        if same {
            return Ok((sim, reference));
        }
        return Err(AgentError::params(
            "the pulses are not on the same time base; pass resample_dt to resample both onto the overlap",
        ));
    }
    let Some(dt) = resample_dt else {
        return Err(AgentError::params("resample_dt must be finite and > 0"));
    };
    let start = sim.t0.max(reference.t0);
    let end = series_end(&sim).min(series_end(&reference));
    let n = overlap_sample_count(start, end, dt)?;
    let sim_pulse = reference::Pulse {
        t0: sim.t0,
        dt: sim.dt,
        accel: sim.accel,
    };
    let ref_pulse = reference::Pulse {
        t0: reference.t0,
        dt: reference.dt,
        accel: reference.accel,
    };
    let sim_out = reference::resample_at(&sim_pulse, start, dt, n)
        .map_err(|e| AgentError::params(format!("resample sim: {e}")))?;
    let ref_out = reference::resample_at(&ref_pulse, start, dt, n)
        .map_err(|e| AgentError::params(format!("resample reference: {e}")))?;
    Ok((
        Series {
            t0: sim_out.t0,
            dt: sim_out.dt,
            accel: sim_out.accel,
        },
        Series {
            t0: ref_out.t0,
            dt: ref_out.dt,
            accel: ref_out.accel,
        },
    ))
}

fn series_end(series: &Series) -> f64 {
    series.t0 + (series.accel.len() - 1) as f64 * series.dt
}

/// How many samples `resample_at` should take on `[start, end]` at `dt`.
///
/// The count is `floor((end - start) / dt) + 1`. A tiny but finite `dt` makes that
/// quotient infinite. The `as usize` cast of an infinity saturates at `usize::MAX`,
/// and adding 1 then overflows. The size is judged in floating point, and the only
/// cast happens after the value is known to fit. A count already over the cap is
/// refused before the trim loop.
fn overlap_sample_count(start: f64, end: f64, dt: f64) -> Result<usize, AgentError> {
    if !dt.is_finite() || dt <= 0.0 {
        return Err(AgentError::params("resample_dt must be finite and > 0"));
    }
    if !start.is_finite() || !end.is_finite() || end < start {
        return Err(AgentError::params("the pulses do not overlap in time"));
    }
    let steps = (end - start) / dt;
    let cap = MAX_PULSE_SAMPLES as f64;
    if !steps.is_finite() || steps < 0.0 || steps >= cap {
        return Err(sample_limit_error(steps));
    }
    // `steps` is finite and below the cap, so its floor fits in usize and adding 1 cannot overflow.
    let base = steps.floor() as usize;
    let Some(mut n) = base.checked_add(1) else {
        return Err(sample_limit_error(steps));
    };
    if n > MAX_PULSE_SAMPLES {
        return Err(sample_limit_error(steps));
    }
    while n > 0 {
        let last_t = start + ((n - 1) as f64) * dt;
        let slack_end = end + dt * 1e-9;
        let past = last_t.is_finite() && slack_end.is_finite() && last_t > slack_end;
        if !past {
            break;
        }
        n -= 1;
    }
    if n < reference::MIN_SAMPLES {
        return Err(AgentError::params(format!(
            "the overlap holds {n} samples at this step; at least {} are needed",
            reference::MIN_SAMPLES
        )));
    }
    Ok(n)
}

/// The refusal `1e-18` already produced: a numbered count when that count fits in
/// `usize`, and the same limit sentence without a cast when the quotient is not a
/// finite usize (a tiny `dt` makes it infinite).
fn sample_limit_error(steps: f64) -> AgentError {
    let fits = steps.is_finite() && steps >= 0.0 && steps < usize::MAX as f64;
    if fits {
        let n = (steps.floor() as usize).saturating_add(1);
        return AgentError::params(format!(
            "resample would produce {n} samples; the limit is {MAX_PULSE_SAMPLES}"
        ));
    }
    AgentError::params(format!(
        "resample would produce more than {MAX_PULSE_SAMPLES} samples; the limit is {MAX_PULSE_SAMPLES}"
    ))
}

struct Measured {
    dv: f64,
    peak: f64,
    peak_time: f64,
    duration: Option<f64>,
    olc: Option<f64>,
}

fn metrics(
    series: &Series,
    threshold: Option<f64>,
    v0: Option<f64>,
) -> Result<Measured, AgentError> {
    let dv = pulse::delta_v(&series.accel, series.dt).map_err(pulse_err)?;
    let (peak, from_zero) = pulse::peak(&series.accel, series.dt).map_err(pulse_err)?;
    let duration = match threshold {
        None => None,
        Some(threshold) => {
            pulse::duration(&series.accel, series.dt, threshold).map_err(pulse_err)?
        }
    };
    let olc = match v0 {
        None => None,
        Some(v0) => pulse::olc(&series.accel, series.dt, v0).map_err(pulse_err)?,
    };
    Ok(Measured {
        dv,
        peak,
        peak_time: series.t0 + from_zero,
        duration,
        olc,
    })
}

fn pulse_err(err: pulse::PulseError) -> AgentError {
    AgentError::params(err.to_string())
}

struct Gates {
    dv: Option<f64>,
    peak: Option<f64>,
    peak_time_s: Option<f64>,
    duration: Option<f64>,
    olc: Option<f64>,
}

impl Gates {
    fn is_empty(&self) -> bool {
        self.dv.is_none()
            && self.peak.is_none()
            && self.peak_time_s.is_none()
            && self.duration.is_none()
            && self.olc.is_none()
    }
}

fn margin_map(value: Option<Value>) -> Result<Gates, AgentError> {
    let Some(value) = value else {
        return Ok(Gates {
            dv: None,
            peak: None,
            peak_time_s: None,
            duration: None,
            olc: None,
        });
    };
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| AgentError::params("margins must be an object"))?;
    let gates = Gates {
        dv: positive_margin(&mut map, "dv")?,
        peak: positive_margin(&mut map, "peak")?,
        peak_time_s: positive_margin(&mut map, "peak_time_s")?,
        duration: positive_margin(&mut map, "duration")?,
        olc: positive_margin(&mut map, "olc")?,
    };
    finish_params(&map)?;
    Ok(gates)
}

fn positive_margin(map: &mut Map<String, Value>, key: &str) -> Result<Option<f64>, AgentError> {
    match take_f64(map, key)? {
        None => Ok(None),
        Some(v) if v > 0.0 => Ok(Some(v)),
        Some(v) => Err(AgentError::params(format!(
            "margins.{key} must be finite and > 0, got {v}"
        ))),
    }
}

struct MetricRow {
    name: &'static str,
    sim: f64,
    reference: f64,
    error_abs: f64,
    /// The error the margin divides: relative, or absolute for peak time.
    error: Option<f64>,
    absolute: bool,
    margin: Option<f64>,
    norm: Option<f64>,
    gated: bool,
    ok: bool,
}

impl MetricRow {
    fn to_json(&self) -> Result<Value, AgentError> {
        let mut out = json!({
            "name": self.name,
            "sim": json_f64(self.sim)?,
            "reference": json_f64(self.reference)?,
            "error_abs": json_f64(self.error_abs)?,
            "absolute": self.absolute,
            "gated": self.gated,
        });
        if let Some(error) = self.error {
            super::json_compat::set(&mut out, "error", json_f64(error)?);
        } else {
            super::json_compat::set(&mut out, "error", Value::Null);
        }
        if let Some(margin) = self.margin {
            super::json_compat::set(&mut out, "margin", json_f64(margin)?);
        }
        if let Some(norm) = self.norm {
            super::json_compat::set(&mut out, "norm", json_f64(norm)?);
        }
        if self.gated {
            super::json_compat::set(&mut out, "ok", Value::Bool(self.ok));
        }
        Ok(out)
    }
}

fn gate(sim: &Measured, reference: &Measured, gates: &Gates) -> Result<Vec<MetricRow>, AgentError> {
    let mut rows = Vec::new();
    rows.push(one("dv_mps", sim.dv, reference.dv, false, gates.dv)?);
    rows.push(one(
        "peak_mps2",
        sim.peak,
        reference.peak,
        false,
        gates.peak,
    )?);
    rows.push(one(
        "peak_time_s",
        sim.peak_time,
        reference.peak_time,
        true,
        gates.peak_time_s,
    )?);
    if let Some(row) = optional_metric(
        "duration_s",
        sim.duration,
        reference.duration,
        gates.duration,
        "duration_threshold",
    )? {
        rows.push(row);
    }
    if let Some(row) = optional_metric(
        "olc_mps2",
        sim.olc,
        reference.olc,
        gates.olc,
        "v0_mps or a reference .meta speed_kmh",
    )? {
        rows.push(row);
    }
    Ok(rows)
}

/// A missing sim duration or OLC counts as 0, matching the pulse report. A missing reference
/// is scored only when the caller did not send a margin for it; otherwise the request is refused.
fn optional_metric(
    name: &'static str,
    sim: Option<f64>,
    reference: Option<f64>,
    margin: Option<f64>,
    how: &str,
) -> Result<Option<MetricRow>, AgentError> {
    match (sim, reference) {
        (None, None) if margin.is_none() => Ok(None),
        (None, None) => Err(AgentError::params(format!(
            "margins cannot score {name}: it is absent (needs {how})"
        ))),
        (_, None) if margin.is_some() => Err(AgentError::params(format!(
            "margins cannot score {name}: the reference value is absent (needs {how})"
        ))),
        (_, None) => Ok(None),
        (sim, Some(reference)) => Ok(Some(one(
            name,
            sim.unwrap_or(0.0),
            reference,
            false,
            margin,
        )?)),
    }
}

fn one(
    name: &'static str,
    sim: f64,
    reference: f64,
    absolute: bool,
    margin: Option<f64>,
) -> Result<MetricRow, AgentError> {
    if !sim.is_finite() || !reference.is_finite() {
        return Err(AgentError::refused(format!("{name} is not finite")));
    }
    let error_abs = sim - reference;
    let error = if absolute {
        Some(error_abs)
    } else if reference != 0.0 {
        Some(error_abs / reference)
    } else if sim == 0.0 {
        Some(0.0)
    } else {
        None
    };
    let (norm, ok) = match (margin, error) {
        (Some(margin), Some(error)) => {
            let norm = error.abs() / margin;
            (Some(norm), sim.is_finite() && norm <= 1.0)
        }
        (Some(_), None) => {
            return Err(AgentError::params(format!(
                "margins cannot score {name}: the reference value is 0"
            )));
        }
        (None, _) => (None, true),
    };
    Ok(MetricRow {
        name,
        sim,
        reference,
        error_abs,
        error,
        absolute,
        margin,
        norm,
        gated: margin.is_some(),
        ok,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pulse() -> Series {
        Series {
            t0: -0.02,
            dt: 0.0001,
            accel: vec![0.0; 3_200],
        }
    }

    #[test]
    fn resample_dt_zero_negative_nan_and_infinite_are_refused() {
        for dt in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = match align(pulse(), pulse(), Some(dt)) {
                Err(err) => err,
                Ok(_) => panic!("dt {dt:?} was accepted"),
            };
            assert!(
                err.message.contains("finite and > 0"),
                "dt {dt:?}: {}",
                err.message
            );
        }
    }

    #[test]
    fn tiny_resample_dt_is_the_sample_limit_not_a_panic() {
        let err = match align(pulse(), pulse(), Some(1e-300)) {
            Err(err) => err,
            Ok(_) => panic!("1e-300 was accepted"),
        };
        assert!(
            err.message.contains("resample would produce"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("the limit is 50000"),
            "{}",
            err.message
        );
    }
}
