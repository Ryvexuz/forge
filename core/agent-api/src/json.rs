//! Deterministic pure-`std` RFC-8259 JSON parser and canonical serializer backed by `foundation::json`.

use std::collections::BTreeMap;

use crate::AgentError;

pub use foundation::json::{JsonValue, MAX_JSON_DEPTH};

pub trait AgentJsonValueExt {
    fn req_object(&self) -> Result<&BTreeMap<String, JsonValue>, AgentError>;
    fn req_array(&self) -> Result<&[JsonValue], AgentError>;
    fn req_str(&self) -> Result<&str, AgentError>;
    fn req_bool(&self) -> Result<bool, AgentError>;
    fn req_i64(&self) -> Result<i64, AgentError>;
    fn req_u64(&self) -> Result<u64, AgentError>;
    fn req_u32(&self) -> Result<u32, AgentError>;
    fn req_usize(&self) -> Result<usize, AgentError>;
    fn req_f64(&self) -> Result<f64, AgentError>;
}

impl AgentJsonValueExt for JsonValue {
    fn req_object(&self) -> Result<&BTreeMap<String, JsonValue>, AgentError> {
        self.as_object()
            .ok_or_else(|| AgentError::SerializationError("expected JSON object".to_string()))
    }

    fn req_array(&self) -> Result<&[JsonValue], AgentError> {
        self.as_array()
            .ok_or_else(|| AgentError::SerializationError("expected JSON array".to_string()))
    }

    fn req_str(&self) -> Result<&str, AgentError> {
        self.as_str()
            .ok_or_else(|| AgentError::SerializationError("expected JSON string".to_string()))
    }

    fn req_bool(&self) -> Result<bool, AgentError> {
        self.as_bool()
            .ok_or_else(|| AgentError::SerializationError("expected JSON boolean".to_string()))
    }

    fn req_i64(&self) -> Result<i64, AgentError> {
        self.as_i64()
            .ok_or_else(|| AgentError::SerializationError("expected JSON integer".to_string()))
    }

    fn req_u64(&self) -> Result<u64, AgentError> {
        let i = self.req_i64()?;
        u64::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected unsigned int, got {i}")))
    }

    fn req_u32(&self) -> Result<u32, AgentError> {
        let i = self.req_i64()?;
        u32::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected u32, got {i}")))
    }

    fn req_usize(&self) -> Result<usize, AgentError> {
        let i = self.req_i64()?;
        usize::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected usize, got {i}")))
    }

    fn req_f64(&self) -> Result<f64, AgentError> {
        self.as_f64()
            .ok_or_else(|| AgentError::SerializationError("expected finite JSON number".to_string()))
    }
}

pub(crate) fn obj_req<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a JsonValue, AgentError> {
    map.get(key)
        .ok_or_else(|| AgentError::SerializationError(format!("missing JSON field '{key}'")))
}

pub(crate) fn obj_req_str<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a str, AgentError> {
    obj_req(map, key)?.req_str()
}

pub(crate) fn obj_opt_str(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, AgentError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => Ok(Some(v.req_str()?.to_string())),
    }
}

pub(crate) fn obj_req_str_vec(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, AgentError> {
    let arr = obj_req(map, key)?.req_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.req_str()?.to_string());
    }
    Ok(out)
}

pub(crate) fn obj_req_f64_3(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<[f64; 3], AgentError> {
    let arr = obj_req(map, key)?.req_array()?;
    if arr.len() != 3 {
        return Err(AgentError::SerializationError(format!(
            "field '{key}' must have 3 elements"
        )));
    }
    Ok([arr[0].req_f64()?, arr[1].req_f64()?, arr[2].req_f64()?])
}

pub(crate) fn obj_req_f64_4(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<[f64; 4], AgentError> {
    let arr = obj_req(map, key)?.req_array()?;
    if arr.len() != 4 {
        return Err(AgentError::SerializationError(format!(
            "field '{key}' must have 4 elements"
        )));
    }
    Ok([
        arr[0].req_f64()?,
        arr[1].req_f64()?,
        arr[2].req_f64()?,
        arr[3].req_f64()?,
    ])
}

pub(crate) fn str_list_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

pub(crate) fn f64_slice_json(items: &[f64]) -> JsonValue {
    JsonValue::Array(items.iter().copied().map(JsonValue::Float).collect())
}

/// Serialize a [`JsonValue`] to compact deterministic canonical JSON.
pub fn to_json_canonical(val: &JsonValue) -> Result<String, AgentError> {
    foundation::json::to_json_canonical(val)
        .map_err(|e| AgentError::SerializationError(e.0))
}

/// Serialize a [`JsonValue`] to deterministic 2-space pretty JSON.
pub fn to_json_pretty(val: &JsonValue) -> Result<String, AgentError> {
    foundation::json::to_json_pretty(val)
        .map_err(|e| AgentError::SerializationError(e.0))
}

/// Parse an RFC-8259 JSON string into a deterministic [`JsonValue`].
pub fn parse_json(input: &str) -> Result<JsonValue, AgentError> {
    foundation::json::parse_json(input).map_err(|e| AgentError::SerializationError(e.0))
}
