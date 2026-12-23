//! Compact spatial diff (~100 tokens for a single-part edit).
//!
//! Lengths are rounded to 3 decimals (mm), volumes to 1 decimal (mm^3). Zero deltas, empty
//! warnings and default flags are omitted. Responses over [`HARD_CAP_TOKENS`] drop trailing part
//! entries and report `"truncated": n` (part names stay listed in `changed`).

use std::collections::BTreeMap;

use agent_api::JsonValue;

use crate::session::{Part, State};

/// Hard token cap for a diff response.
pub const HARD_CAP_TOKENS: usize = 400;

/// Rounds to `decimals` places and emits an integer when the result is whole.
///
/// Non-finite input becomes `null` (JSON has no NaN or infinity); values too large to scale
/// are emitted unrounded.
pub fn num(v: f64, decimals: i32) -> JsonValue {
    if !v.is_finite() {
        return JsonValue::Null;
    }
    let f = 10f64.powi(decimals);
    if !(v * f).is_finite() {
        return JsonValue::Float(v);
    }
    let r = (v * f).round() / f;
    let r = if r == 0.0 { 0.0 } else { r };
    if r.fract() == 0.0 && r.abs() < 1e15 {
        JsonValue::Int(r as i64)
    } else {
        JsonValue::Float(r)
    }
}

fn mm(v: f64) -> JsonValue {
    num(v, 3)
}

fn vol(v: f64) -> JsonValue {
    num(v, 1)
}

fn rounded(v: f64, decimals: i32) -> f64 {
    let f = 10f64.powi(decimals);
    if !(v * f).is_finite() {
        return v;
    }
    (v * f).round() / f
}

fn triple(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(v.iter().map(|&c| mm(c)).collect())
}

fn strings(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

/// Compact (or full) record for one part, with deltas against `prev`.
pub fn part_entry(
    part: &Part,
    prev: Option<&Part>,
    added: Option<&[String]>,
    full: bool,
) -> JsonValue {
    let s = &part.summary;
    let mut m = BTreeMap::new();
    m.insert(
        "kernel".to_string(),
        JsonValue::String(s.engine.kernel().as_str().into()),
    );
    m.insert(
        "bbox_mm".to_string(),
        JsonValue::Array(vec![triple(s.bbox_min), triple(s.bbox_max)]),
    );
    m.insert("volume_mm3".to_string(), vol(s.volume_mm3));
    m.insert("faces".to_string(), JsonValue::Int(s.faces as i64));
    m.insert("edges".to_string(), JsonValue::Int(s.edges as i64));
    m.insert("valid".to_string(), JsonValue::Bool(s.valid));
    m.insert("closed".to_string(), JsonValue::Bool(s.closed));
    if let Some(p) = prev {
        let ps = &p.summary;
        let size = |x: &crate::kernel::Summary, i: usize| x.bbox_max[i] - x.bbox_min[i];
        let d: [f64; 3] = std::array::from_fn(|i| rounded(size(s, i), 3) - rounded(size(ps, i), 3));
        if d.iter().all(|c| c.is_finite()) && d.iter().any(|c| rounded(*c, 3) != 0.0) {
            m.insert("d_bbox_mm".to_string(), triple(d));
        }
        let dv = rounded(s.volume_mm3, 1) - rounded(ps.volume_mm3, 1);
        if dv.is_finite() && rounded(dv, 1) != 0.0 {
            m.insert("d_volume_mm3".to_string(), vol(dv));
        }
        let df = s.faces as i64 - ps.faces as i64;
        if df != 0 {
            m.insert("d_faces".to_string(), JsonValue::Int(df));
        }
        if s.engine.kernel() != ps.engine.kernel() {
            m.insert(
                "was".to_string(),
                JsonValue::String(ps.engine.kernel().as_str().into()),
            );
        }
    }
    if let Some(a) = added
        && !a.is_empty()
    {
        m.insert("features_added".to_string(), strings(a));
    }
    if full {
        m.insert(
            "backend".to_string(),
            JsonValue::String(s.engine.backend_name().into()),
        );
        m.insert("area_mm2".to_string(), num(s.area_mm2, 1));
        m.insert("solids".to_string(), JsonValue::Int(s.solids as i64));
        if let Some(t) = s.triangles {
            m.insert("triangles".to_string(), JsonValue::Int(t as i64));
        }
        if let Some(e) = s.euler {
            m.insert("euler".to_string(), JsonValue::Int(e));
        }
        m.insert("features".to_string(), strings(&part.features));
        if let Some(l) = &part.label {
            m.insert("label".to_string(), JsonValue::String(l.clone()));
        }
    }
    JsonValue::Object(m)
}

/// Inputs for [`build`].
pub struct DiffInput<'a> {
    pub rev: u64,
    pub pre: &'a State,
    pub post: &'a State,
    pub changed: &'a [String],
    pub removed: &'a [String],
    pub added: &'a BTreeMap<String, Vec<String>>,
    pub warn: &'a [String],
    pub full: bool,
}

/// Builds the diff object and applies the hard token cap.
pub fn build(d: &DiffInput<'_>) -> JsonValue {
    let mut m = BTreeMap::new();
    m.insert("rev".to_string(), JsonValue::Int(d.rev as i64));
    m.insert("ok".to_string(), JsonValue::Bool(true));
    m.insert("changed".to_string(), strings(d.changed));
    // These are existing reserved DSL words. Legal part names cannot
    // overwrite them, including on undo, redo and checkpoint restore.
    if d.pre.units != d.post.units {
        m.insert(
            "units".into(),
            JsonValue::String(d.post.units.as_str().into()),
        );
    }
    if d.pre.kernel != d.post.kernel {
        m.insert(
            "kernel".into(),
            JsonValue::String(d.post.kernel.as_str().into()),
        );
    }
    if !d.removed.is_empty() {
        m.insert("removed".to_string(), strings(d.removed));
    }
    if !d.warn.is_empty() {
        m.insert("warn".to_string(), strings(d.warn));
    }
    let base = JsonValue::Object(m.clone());
    let mut used = estimate_tokens(&to_text(&base));
    let mut truncated = 0i64;
    for name in d.changed {
        let Some(part) = d.post.parts.get(name) else {
            continue;
        };
        if truncated > 0 {
            truncated += 1;
            continue;
        }
        let previous = d.pre.parts.get(name);
        let mut entry = part_entry(part, previous, d.added.get(name).map(Vec::as_slice), d.full);
        if part.label.as_ref() != previous.and_then(|p| p.label.as_ref())
            && let JsonValue::Object(fields) = &mut entry
        {
            let label = part
                .label
                .clone()
                .map_or(JsonValue::Null, JsonValue::String);
            fields.insert("label".into(), label);
        }
        let cost = estimate_tokens(&to_text(&entry)) + estimate_tokens(name) + 2;
        if !d.full && used + cost > HARD_CAP_TOKENS {
            truncated = 1;
            continue;
        }
        used += cost;
        m.insert(name.clone(), entry);
    }
    if truncated > 0 {
        m.insert("truncated".to_string(), JsonValue::Int(truncated));
    }
    JsonValue::Object(m)
}

/// Compact JSON text (no whitespace).
pub fn to_text(v: &JsonValue) -> String {
    agent_api::to_json_canonical(v).unwrap_or_default()
}

/// Approximate BPE token count (o200k-style), deliberately on the high side.
///
/// Letter runs cost one token per 6 characters, digit runs one per 3 digits, and each
/// punctuation character one token (adjacent pairs such as `":` or `,"` merge into one).
pub fn estimate_tokens(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut n = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphabetic() || c == '_' {
            let s = i;
            while i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '_') {
                i += 1;
            }
            n += (i - s).div_ceil(6);
        } else if c.is_ascii_digit() {
            let s = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            n += (i - s).div_ceil(3);
        } else if c.is_whitespace() {
            let s = i;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            n += usize::from(i - s > 1);
        } else {
            let s = i;
            while i < chars.len()
                && !(chars[i].is_ascii_alphanumeric()
                    || chars[i] == '_'
                    || chars[i].is_whitespace())
            {
                i += 1;
            }
            n += (i - s).div_ceil(2);
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_and_integers() {
        assert_eq!(num(80.0, 3), JsonValue::Int(80));
        assert_eq!(num(1.23456, 3), JsonValue::Float(1.235));
        assert_eq!(num(-0.0001, 3), JsonValue::Int(0));
        assert_eq!(num(38412.649, 1), JsonValue::Float(38412.6));
    }

    #[test]
    fn non_finite_numbers_stay_valid_json() {
        assert_eq!(num(f64::NAN, 3), JsonValue::Null);
        assert_eq!(num(f64::INFINITY, 1), JsonValue::Null);
        assert_eq!(num(f64::NEG_INFINITY, 3), JsonValue::Null);
        // Scaling 1e306 by 1e3 overflows; the value is emitted unrounded instead of as inf.
        assert_eq!(num(1e306, 3), JsonValue::Float(1e306));
        assert_eq!(rounded(f64::MAX, 3), f64::MAX);
        let v = JsonValue::Array(vec![num(f64::NAN, 3), num(1e306, 3)]);
        let text = to_text(&v);
        assert!(!text.is_empty(), "serialization must not fail");
        assert!(!text.contains("inf") && !text.contains("NaN"), "{text}");
    }

    #[test]
    fn token_estimate_is_reasonable() {
        assert_eq!(estimate_tokens("hello"), 1);
        assert_eq!(estimate_tokens("{\"rev\":7}"), 5);
        assert!(estimate_tokens("features_added") >= 2);
    }
}
