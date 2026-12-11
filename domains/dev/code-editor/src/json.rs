use crate::error::EditorError;
use foundation::json::{JsonOptions, JsonValue as FoundationJson, parse_json_with_options, to_json_compact};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl From<FoundationJson> for JsonValue {
    fn from(v: FoundationJson) -> Self {
        match v {
            FoundationJson::Null => Self::Null,
            FoundationJson::Bool(b) => Self::Bool(b),
            FoundationJson::Int(i) => Self::Integer(i),
            FoundationJson::Float(f) => Self::Float(f),
            FoundationJson::String(s) => Self::String(s),
            FoundationJson::Array(a) => Self::Array(a.into_iter().map(Self::from).collect()),
            FoundationJson::Object(o) => {
                Self::Object(o.into_iter().map(|(k, v)| (k, Self::from(v))).collect())
            }
        }
    }
}

impl JsonValue {
    fn to_foundation(&self) -> FoundationJson {
        match self {
            Self::Null => FoundationJson::Null,
            Self::Bool(b) => FoundationJson::Bool(*b),
            Self::Integer(i) => FoundationJson::Int(*i),
            Self::Float(f) => FoundationJson::Float(*f),
            Self::String(s) => FoundationJson::String(s.clone()),
            Self::Array(a) => FoundationJson::Array(a.iter().map(Self::to_foundation).collect()),
            Self::Object(o) => FoundationJson::Object(
                o.iter()
                    .map(|(k, v)| (k.clone(), v.to_foundation()))
                    .collect(),
            ),
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Integer(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Integer(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?.get(key)
    }

    pub fn parse(src: &str, max_bytes: usize, max_depth: usize) -> Result<Self, EditorError> {
        parse_json_with_options(src, JsonOptions::strict(max_bytes, max_depth))
            .map(Self::from)
            .map_err(|e| EditorError::JsonError(e.0))
    }

    pub fn to_json_string(&self) -> Result<String, EditorError> {
        to_json_compact(&self.to_foundation()).map_err(|e| EditorError::JsonError(e.0))
    }
}
