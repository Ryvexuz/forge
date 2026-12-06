use crate::block::Block;
use core::fmt;

/// Named error type for all `audio-dsp` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DspError {
    InvalidConfig(String),
    BlockMismatch(String),
    CycleDetected { nodes: Vec<String> },
    UnknownNode(String),
    DuplicateNode(String),
    FormatError { line: usize, reason: String },
    UnsupportedFormatVersion(u32),
    PluginError(String),
    SinkError(String),
}

impl fmt::Display for DspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid configuration: {msg}"),
            Self::BlockMismatch(msg) => write!(f, "block mismatch: {msg}"),
            Self::CycleDetected { nodes } => {
                write!(f, "cycle detected involving nodes: {}", nodes.join(", "))
            }
            Self::UnknownNode(name) => write!(f, "unknown node: {name}"),
            Self::DuplicateNode(name) => write!(f, "duplicate node: {name}"),
            Self::FormatError { line, reason } => {
                write!(f, "session format error at line {line}: {reason}")
            }
            Self::UnsupportedFormatVersion(v) => {
                write!(f, "unsupported session format version: {v}")
            }
            Self::PluginError(msg) => write!(f, "plugin error: {msg}"),
            Self::SinkError(msg) => write!(f, "sink error: {msg}"),
        }
    }
}

impl std::error::Error for DspError {}

/// Audio block processor interface.
pub trait Processor {
    fn prepare(&mut self, sample_rate: u32, max_frames: usize) -> Result<(), DspError>;
    fn process(&mut self, block: &mut Block) -> Result<(), DspError>;
}
