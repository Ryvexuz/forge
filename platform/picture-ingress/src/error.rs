//! Decode failures. Every malformed file returns one of these; nothing panics.

use std::fmt;

/// Why a picture could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The bytes are not a PNG, JPEG or BMP this decoder recognises.
    UnknownFormat,
    /// The file is truncated or internally inconsistent.
    Malformed(String),
    /// A declared size is past the caller's limits.
    Limit(String),
    /// The format is recognised but this variant is not decoded yet.
    Unsupported(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat => write!(f, "the picture is of no known kind"),
            Self::Malformed(msg) => write!(f, "the picture cannot be read: {msg}"),
            Self::Limit(msg) => write!(f, "the picture is too large: {msg}"),
            Self::Unsupported(msg) => write!(f, "the picture uses an unsupported feature: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) fn malformed(msg: impl Into<String>) -> Error {
    Error::Malformed(msg.into())
}

pub(crate) fn limit(msg: impl Into<String>) -> Error {
    Error::Limit(msg.into())
}

pub(crate) fn unsupported(msg: impl Into<String>) -> Error {
    Error::Unsupported(msg.into())
}
