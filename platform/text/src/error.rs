use std::fmt;

/// Error type for all text, font, shaping, layout, rendering, and FFI operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextError {
    InvalidFont(String),
    MissingTable(&'static str),
    InvalidArg(String),
    Io(String),
    WireFormat(String),
    Abi(String),
    Layout(String),
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextError::InvalidFont(msg) => write!(f, "invalid font: {msg}"),
            TextError::MissingTable(tag) => write!(f, "missing font table: {tag}"),
            TextError::InvalidArg(msg) => write!(f, "invalid argument: {msg}"),
            TextError::Io(msg) => write!(f, "I/O error: {msg}"),
            TextError::WireFormat(msg) => write!(f, "wire format error: {msg}"),
            TextError::Abi(msg) => write!(f, "ABI error: {msg}"),
            TextError::Layout(msg) => write!(f, "layout error: {msg}"),
        }
    }
}

impl std::error::Error for TextError {}

impl From<std::io::Error> for TextError {
    fn from(err: std::io::Error) -> Self {
        TextError::Io(err.to_string())
    }
}
