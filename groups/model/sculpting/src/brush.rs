//! Node 2.2 exported `dab_stream_v1` parser and 3D sculpt brush displacement evaluator.

use std::fmt;

use crate::config::SculptConfig;
use crate::mesh::SculptMesh;

#[derive(Debug, Clone, PartialEq)]
pub struct SculptDab {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub radius: f64,
    pub strength: f64,
    pub pressure: f64,
    pub spacing: f64,
    pub stabilizer: f64,
    pub timestamp_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrushError {
    BadSchema,
    TooManyOrZeroDabs,
    MalformedRow(usize),
    OutOfBandDab(&'static str),
}

impl fmt::Display for BrushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSchema => write!(f, "expected dab_stream_v1 header"),
            Self::TooManyOrZeroDabs => write!(f, "dab stream empty or exceeds max_dabs"),
            Self::MalformedRow(r) => write!(f, "malformed dab row {r}"),
            Self::OutOfBandDab(k) => write!(f, "out-of-band or non-finite dab field `{k}`"),
        }
    }
}

impl std::error::Error for BrushError {}

/// Parses strict `dab_stream_v1` CSV stream exported by Node `2.2` brush-engine.
pub fn parse_dab_stream(raw: &str, cfg: &SculptConfig) -> Result<Vec<SculptDab>, BrushError> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let Some(hdr) = lines.next() else {
        return Err(BrushError::TooManyOrZeroDabs);
    };
    if hdr != "schema=dab_stream_v1" {
        return Err(BrushError::BadSchema);
    }
    let mut dabs = Vec::new();
    let mut prev_ts = 0_u64;
    for (idx, line) in lines.enumerate() {
        if dabs.len() >= cfg.max_dabs {
            return Err(BrushError::TooManyOrZeroDabs);
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() != 9 {
            return Err(BrushError::MalformedRow(idx + 2));
        }
        let p = |i: usize, k: &'static str| -> Result<f64, BrushError> {
            let v: f64 = cols[i].parse().map_err(|_| BrushError::MalformedRow(idx + 2))?;
            if !v.is_finite() {
                return Err(BrushError::OutOfBandDab(k));
            }
            Ok(v)
        };
        let x = p(0, "x")?;
        let y = p(1, "y")?;
        let z = p(2, "z")?;
        let radius = p(3, "radius")?;
        let strength = p(4, "strength")?;
        let pressure = p(5, "pressure")?;
        let spacing = p(6, "spacing")?;
        let stabilizer = p(7, "stabilizer")?;
        let timestamp_us: u64 = cols[8].parse().map_err(|_| BrushError::MalformedRow(idx + 2))?;
        if x.abs() > cfg.coord_abs_max || y.abs() > cfg.coord_abs_max || z.abs() > cfg.coord_abs_max {
            return Err(BrushError::OutOfBandDab("coord_abs_max"));
        }
        if radius < cfg.radius_min || radius > cfg.radius_max {
            return Err(BrushError::OutOfBandDab("radius"));
        }
        if strength.abs() > cfg.strength_max {
            return Err(BrushError::OutOfBandDab("strength"));
        }
        if !(0.0..=1.0).contains(&pressure) || spacing <= 0.0 || !(0.0..=1.0).contains(&stabilizer) {
            return Err(BrushError::OutOfBandDab("brush_params"));
        }
        if !dabs.is_empty() && timestamp_us < prev_ts {
            return Err(BrushError::OutOfBandDab("timestamp_monotonic"));
        }
        prev_ts = timestamp_us;
        dabs.push(SculptDab {
            x,
            y,
            z,
            radius,
            strength,
            pressure,
            spacing,
            stabilizer,
            timestamp_us,
        });
    }
    if dabs.is_empty() {
        return Err(BrushError::TooManyOrZeroDabs);
    }
    Ok(dabs)
}

/// Applies one validated sculpt dab along vertex normals with quartic smooth falloff `(1 - (d/r)^2)^2`.
pub fn apply_dab(mesh: &mut SculptMesh, dab: &SculptDab, cfg: &SculptConfig) -> Result<usize, BrushError> {
    if !dab.radius.is_finite() || dab.radius < cfg.radius_min || dab.radius > cfg.radius_max {
        return Err(BrushError::OutOfBandDab("radius"));
    }
    if !dab.pressure.is_finite() || !(0.0..=1.0).contains(&dab.pressure) || !dab.strength.is_finite() {
        return Err(BrushError::OutOfBandDab("strength"));
    }
    let r2 = dab.radius * dab.radius;
    let inv_r2 = 1.0 / r2;
    let mut touched = 0_usize;
    for i in 0..mesh.positions.len() {
        let p = mesh.positions[i];
        let dx = p[0] - dab.x;
        let dy = p[1] - dab.y;
        let dz = p[2] - dab.z;
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < r2 {
            let t = 1.0 - d2 * inv_r2;
            let falloff = t * t;
            let disp = dab.strength * dab.pressure * mesh.vert_masks[i] * falloff;
            let n = mesh.normals[i];
            let np = [p[0] + n[0] * disp, p[1] + n[1] * disp, p[2] + n[2] * disp];
            if np.iter().any(|c| !c.is_finite() || c.abs() > cfg.coord_abs_max) {
                return Err(BrushError::OutOfBandDab("coord_abs_max"));
            }
            mesh.positions[i] = np;
            touched += 1;
        }
    }
    mesh.recompute_normals();
    Ok(touched)
}
