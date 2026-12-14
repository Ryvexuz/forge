//! Strict multi-application color acceptance judge (Node 1.11 cm5, cm7).
//!
//! Compares each consuming app capture independently against frozen reference float/u8 images,
//! enforces exact roster set equality (no missing/extra/duplicate app IDs), matching provenance
//! hashes, and zero samples exceeding tolerance (`linear_abs_tol`, `reference_abs_tol`, `display_code_tol`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::hash::sha256_hex;

/// Threshold profile constants documented in `docs/nodes/1.11.md`.
pub const LINEAR_ABS_TOL: f32 = 0.000_002;
pub const REFERENCE_ABS_TOL: f32 = 0.000_02;
pub const DISPLAY_CODE_TOL: u8 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceCase {
    pub case_id: String,
    pub width: u32,
    pub height: u32,
    pub config_hash: String,
    pub view_id: String,
    pub float_rgb: Vec<[f32; 3]>,
    pub code_rgb: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppCapture {
    pub app_id: String,
    pub case_id: String,
    pub executable_hash: String,
    pub config_hash: String,
    pub view_id: String,
    pub width: u32,
    pub height: u32,
    pub float_rgb: Vec<[f32; 3]>,
    pub code_rgb: Vec<[u8; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaseJudgement {
    pub app_id: String,
    pub case_id: String,
    pub samples: usize,
    pub max_abs: f32,
    pub max_code: u8,
    pub over_limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptanceError {
    EmptyRosterOrReferences,
    DuplicateAppOrCase(String),
    MissingAppCapture(String),
    ExtraAppCapture(String),
    StaleProvenance(String),
    MalformedCapture(String),
    ToleranceExceeded {
        app_id: String,
        case_id: String,
        max_abs: String,
        max_code: u8,
        over_limit: usize,
    },
}

impl fmt::Display for AcceptanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRosterOrReferences => write!(f, "roster or reference list is empty"),
            Self::DuplicateAppOrCase(m) => write!(f, "duplicate entry: {m}"),
            Self::MissingAppCapture(m) => write!(f, "missing required app capture: {m}"),
            Self::ExtraAppCapture(m) => write!(f, "unexpected unrostered capture: {m}"),
            Self::StaleProvenance(m) => write!(f, "stale or mismatched provenance: {m}"),
            Self::MalformedCapture(m) => write!(f, "malformed capture buffer: {m}"),
            Self::ToleranceExceeded {
                app_id,
                case_id,
                max_abs,
                max_code,
                over_limit,
            } => write!(
                f,
                "tolerance exceeded for app={app_id} case={case_id}: max_abs={max_abs} max_code={max_code} over_limit={over_limit}"
            ),
        }
    }
}

impl std::error::Error for AcceptanceError {}

/// Judges all submitted `AppCapture` records against `roster` (app_id -> pinned executable_hash)
/// and frozen `references`. Fails closed on any missing/duplicate/stale/corrupted entry.
pub fn judge_all_apps(
    roster: &BTreeMap<String, String>,
    references: &[ReferenceCase],
    captures: &[AppCapture],
    float_tol: f32,
    code_tol: u8,
) -> Result<Vec<CaseJudgement>, AcceptanceError> {
    if roster.is_empty() || references.is_empty() {
        return Err(AcceptanceError::EmptyRosterOrReferences);
    }
    if !float_tol.is_finite() || float_tol < 0.0 {
        return Err(AcceptanceError::MalformedCapture(
            "float tolerance must be finite and nonnegative".into(),
        ));
    }

    let mut ref_map: BTreeMap<&str, &ReferenceCase> = BTreeMap::new();
    for r in references {
        let area = u64::from(r.width) * u64::from(r.height);
        if area == 0
            || area != r.float_rgb.len() as u64
            || r.float_rgb.len() != r.code_rgb.len()
            || r.float_rgb.iter().flatten().any(|sample| !sample.is_finite())
        {
            return Err(AcceptanceError::MalformedCapture(format!("invalid reference case `{}`", r.case_id)));
        }
        if ref_map.insert(r.case_id.as_str(), r).is_some() {
            return Err(AcceptanceError::DuplicateAppOrCase(format!("reference case `{}`", r.case_id)));
        }
    }

    let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut results = Vec::with_capacity(captures.len());

    for cap in captures {
        let Some(expected_exe_hash) = roster.get(&cap.app_id) else {
            return Err(AcceptanceError::ExtraAppCapture(cap.app_id.clone()));
        };
        if !seen_pairs.insert((cap.app_id.clone(), cap.case_id.clone())) {
            return Err(AcceptanceError::DuplicateAppOrCase(format!(
                "app={} case={}",
                cap.app_id, cap.case_id
            )));
        }
        let Some(ref_case) = ref_map.get(cap.case_id.as_str()) else {
            return Err(AcceptanceError::ExtraAppCapture(format!(
                "unknown case `{}` from app `{}`",
                cap.case_id, cap.app_id
            )));
        };
        if &cap.executable_hash != expected_exe_hash {
            return Err(AcceptanceError::StaleProvenance(format!(
                "app={} exe hash mismatch",
                cap.app_id
            )));
        }
        if cap.config_hash != ref_case.config_hash || cap.view_id != ref_case.view_id {
            return Err(AcceptanceError::StaleProvenance(format!(
                "app={} case={} config or view mismatch",
                cap.app_id, cap.case_id
            )));
        }
        if cap.width != ref_case.width
            || cap.height != ref_case.height
            || cap.float_rgb.len() != ref_case.float_rgb.len()
            || cap.code_rgb.len() != ref_case.code_rgb.len()
        {
            return Err(AcceptanceError::MalformedCapture(format!(
                "app={} case={} dimension or length mismatch",
                cap.app_id, cap.case_id
            )));
        }

        let mut max_abs = 0.0_f32;
        let mut max_code = 0_u8;
        let mut over_limit = 0_usize;
        let samples = cap.float_rgb.len() * 3;

        for (i, (got_f, ref_f)) in cap.float_rgb.iter().zip(ref_case.float_rgb.iter()).enumerate() {
            let got_c = cap.code_rgb[i];
            let ref_c = ref_case.code_rgb[i];
            for ch in 0..3 {
                if !got_f[ch].is_finite() {
                    return Err(AcceptanceError::MalformedCapture(format!(
                        "app={} case={} non-finite sample at pixel {i} ch {ch}",
                        cap.app_id, cap.case_id
                    )));
                }
                let abs_err = (got_f[ch] - ref_f[ch]).abs();
                let code_err = got_c[ch].abs_diff(ref_c[ch]);
                if abs_err > max_abs {
                    max_abs = abs_err;
                }
                if code_err > max_code {
                    max_code = code_err;
                }
                if abs_err > float_tol || code_err > code_tol {
                    over_limit += 1;
                }
            }
        }

        if over_limit > 0 {
            return Err(AcceptanceError::ToleranceExceeded {
                app_id: cap.app_id.clone(),
                case_id: cap.case_id.clone(),
                max_abs: format!("{max_abs:.6}"),
                max_code,
                over_limit,
            });
        }

        results.push(CaseJudgement {
            app_id: cap.app_id.clone(),
            case_id: cap.case_id.clone(),
            samples,
            max_abs,
            max_code,
            over_limit,
        });
    }

    // Verify exact completeness over every (roster app, reference case) pair.
    for app_id in roster.keys() {
        for r in references {
            if !seen_pairs.contains(&(app_id.clone(), r.case_id.clone())) {
                return Err(AcceptanceError::MissingAppCapture(format!(
                    "app={app_id} case={}",
                    r.case_id
                )));
            }
        }
    }

    Ok(results)
}

#[must_use]
pub fn digest_float_rgb(rgb: &[[f32; 3]]) -> String {
    let mut bytes = Vec::with_capacity(rgb.len() * 12);
    for px in rgb {
        for v in px {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    sha256_hex(&bytes)
}
