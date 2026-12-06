//! Language-neutral service trait boundaries consumed by the editor shell.

use crate::protocol::{CoreEdit, CoreValue, PanelInputMsg};
use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyType {
    Bool,
    Int,
    Float,
    Text,
    Enum,
    Id,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDescriptor {
    pub object_id: u64,
    pub key: String,
    pub ty: PropertyType,
    pub value: CoreValue,
    pub editable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireframeEdge {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEditError {
    EmptyBatch,
    UnknownObject { index: usize, id: u64 },
    UnknownProperty { index: usize, id: u64, key: String },
    TypeMismatch { index: usize, key: String, expected: String, got: String },
    NonFiniteFloat { index: usize, key: String },
    OutOfRange { index: usize, key: String },
    ReadOnly { index: usize, key: String },
}

impl CoreEditError {
    pub fn edit_index(&self) -> Option<usize> {
        match self {
            Self::EmptyBatch => None,
            Self::UnknownObject { index, .. }
            | Self::UnknownProperty { index, .. }
            | Self::TypeMismatch { index, .. }
            | Self::NonFiniteFloat { index, .. }
            | Self::OutOfRange { index, .. }
            | Self::ReadOnly { index, .. } => Some(*index),
        }
    }
}

impl fmt::Display for CoreEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBatch => write!(f, "empty edit batch"),
            Self::UnknownObject { index, id } => {
                write!(f, "edit[{index}]: unknown core object id {id}")
            }
            Self::UnknownProperty { index, id, key } => {
                write!(f, "edit[{index}]: unknown property '{key}' on object {id}")
            }
            Self::TypeMismatch {
                index,
                key,
                expected,
                got,
            } => write!(
                f,
                "edit[{index}]: type mismatch for '{key}': expected {expected}, got {got}"
            ),
            Self::NonFiniteFloat { index, key } => {
                write!(f, "edit[{index}]: non-finite float for '{key}'")
            }
            Self::OutOfRange { index, key } => {
                write!(f, "edit[{index}]: value out of range for '{key}'")
            }
            Self::ReadOnly { index, key } => {
                write!(f, "edit[{index}]: property '{key}' is read-only")
            }
        }
    }
}

impl std::error::Error for CoreEditError {}

/// Shared live core boundary. Modes read references/views and mutate only via atomic `apply_checked`.
pub trait CoreAccess {
    fn revision(&self) -> u64;
    fn content_hash(&self) -> u64;
    fn selected_id(&self) -> Option<u64>;
    fn object_exists(&self, id: u64) -> bool;
    fn wireframe_edges(&self, id: u64, out: &mut Vec<WireframeEdge>);
    fn properties_for(&self, id: u64) -> Vec<PropertyDescriptor>;
    fn outliner_count(&self) -> usize;
    fn outliner_range(&self, start: usize, count: usize, out: &mut Vec<(u64, String)>);
    fn log_count(&self) -> usize;
    fn log_range(&self, start: usize, count: usize, out: &mut Vec<String>);
    fn apply_checked(&mut self, edits: &[CoreEdit]) -> Result<u64, CoreEditError>;
    fn validate(&self) -> Result<(), String>;
    fn copy_call_count(&self) -> u64;
    fn snapshot_copy_forbidden(&self) -> Vec<u8>;
}

/// Opaque handle wrapper around [`CoreAccess`] held by the shell.
pub struct CoreHandle<'a> {
    inner: &'a mut dyn CoreAccess,
}

impl<'a> CoreHandle<'a> {
    pub fn new(inner: &'a mut dyn CoreAccess) -> Self {
        Self { inner }
    }

    pub fn as_core(&self) -> &dyn CoreAccess {
        self.inner
    }

    pub fn as_core_mut(&mut self) -> &mut dyn CoreAccess {
        self.inner
    }
}

/// Text measurement service backed by a glyph atlas or shaping engine.
pub trait TextService {
    fn cell_size(&self) -> (i32, i32);
    fn glyph_advance(&self, ch: char) -> i32;
    fn measure_ascii(&self, s: &str) -> i32;
}

/// Window or replayed input event source.
pub trait InputSource {
    fn poll_events(&mut self) -> Vec<PanelInputMsg>;
}

/// Inspector field descriptor provider.
pub trait PropertySource {
    fn list_properties(&self, object_id: u64) -> Vec<PropertyDescriptor>;
}

/// Checked command execution sink.
pub trait CommandSink {
    fn apply_command(&mut self, edits: &[CoreEdit]) -> Result<u64, CoreEditError>;
    fn revert_last(&mut self) -> Result<(), CoreEditError>;
}
