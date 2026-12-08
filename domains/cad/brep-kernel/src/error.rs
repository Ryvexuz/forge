use std::fmt;

#[derive(Debug)]
pub enum CadError {
    InvalidSettings { detail: String },
    UnsupportedFormat { detail: String },
    InvalidInput { context: String, detail: String },
    OutOfBand { field: String, detail: String },
    NonFinite { context: String },
    ResourceLimit { context: String },
    UnsafePath { path: String, reason: String },
    TopologyError { detail: String },
    SelectionError { detail: String },
    FilletError { detail: String },
    IncompleteArtifact { detail: String },
    Io { path: String, source: std::io::Error },
}

impl CadError {
    pub fn invalid_settings(detail: impl Into<String>) -> Self {
        Self::InvalidSettings {
            detail: detail.into(),
        }
    }

    pub fn unsupported_format(detail: impl Into<String>) -> Self {
        Self::UnsupportedFormat {
            detail: detail.into(),
        }
    }

    pub fn invalid_input(context: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::InvalidInput {
            context: context.into(),
            detail: detail.into(),
        }
    }

    pub fn out_of_band(field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::OutOfBand {
            field: field.into(),
            detail: detail.into(),
        }
    }

    pub fn non_finite(context: impl Into<String>) -> Self {
        Self::NonFinite {
            context: context.into(),
        }
    }

    pub fn resource_limit(context: impl Into<String>) -> Self {
        Self::ResourceLimit {
            context: context.into(),
        }
    }

    pub fn unsafe_path(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::UnsafePath {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub fn topology(detail: impl Into<String>) -> Self {
        Self::TopologyError {
            detail: detail.into(),
        }
    }

    pub fn selection(detail: impl Into<String>) -> Self {
        Self::SelectionError {
            detail: detail.into(),
        }
    }

    pub fn fillet(detail: impl Into<String>) -> Self {
        Self::FilletError {
            detail: detail.into(),
        }
    }

    pub fn incomplete_artifact(detail: impl Into<String>) -> Self {
        Self::IncompleteArtifact {
            detail: detail.into(),
        }
    }

    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for CadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::UnsupportedFormat { detail } => write!(f, "unsupported format: {detail}"),
            Self::InvalidInput { context, detail } => {
                write!(f, "invalid input ({context}): {detail}")
            }
            Self::OutOfBand { field, detail } => write!(f, "out-of-band `{field}`: {detail}"),
            Self::NonFinite { context } => write!(f, "non-finite value: {context}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::TopologyError { detail } => write!(f, "topology error: {detail}"),
            Self::SelectionError { detail } => write!(f, "selection error: {detail}"),
            Self::FilletError { detail } => write!(f, "fillet error: {detail}"),
            Self::IncompleteArtifact { detail } => write!(f, "incomplete artifact: {detail}"),
            Self::Io { path, source } => write!(f, "I/O error at `{path}`: {source}"),
        }
    }
}

impl std::error::Error for CadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
