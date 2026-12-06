use std::fmt;

#[derive(Debug)]
pub enum EdaError {
    InvalidSettings { detail: String },
    InvalidInput { context: String, detail: String },
    ErcViolation { detail: String },
    RoutingFailed { unrouted_nets: Vec<String>, detail: String },
    DrcViolation { violation_count: usize, detail: String },
    GerberFormat { line: usize, detail: String },
    ExcellonFormat { line: usize, detail: String },
    RoundTripMismatch { detail: String },
    NonFinite { context: String },
    ResourceLimit { context: String },
    UnsafePath { path: String, reason: String },
    Io { path: String, source: std::io::Error },
}

impl EdaError {
    pub(crate) fn invalid_settings(detail: impl Into<String>) -> Self {
        Self::InvalidSettings {
            detail: detail.into(),
        }
    }

    pub(crate) fn invalid_input(context: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::InvalidInput {
            context: context.into(),
            detail: detail.into(),
        }
    }

    pub(crate) fn erc(detail: impl Into<String>) -> Self {
        Self::ErcViolation {
            detail: detail.into(),
        }
    }

    pub(crate) fn non_finite(context: impl Into<String>) -> Self {
        Self::NonFinite {
            context: context.into(),
        }
    }

    pub(crate) fn resource_limit(context: impl Into<String>) -> Self {
        Self::ResourceLimit {
            context: context.into(),
        }
    }

    pub(crate) fn unsafe_path(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::UnsafePath {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub(crate) fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for EdaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::InvalidInput { context, detail } => {
                write!(f, "invalid input ({context}): {detail}")
            }
            Self::ErcViolation { detail } => write!(f, "ERC violation: {detail}"),
            Self::RoutingFailed {
                unrouted_nets,
                detail,
            } => write!(
                f,
                "routing failed for {} net(s) [{}]: {detail}",
                unrouted_nets.len(),
                unrouted_nets.join(", ")
            ),
            Self::DrcViolation {
                violation_count,
                detail,
            } => write!(f, "DRC failed with {violation_count} violation(s): {detail}"),
            Self::GerberFormat { line, detail } => {
                write!(f, "Gerber RS-274X format error at line {line}: {detail}")
            }
            Self::ExcellonFormat { line, detail } => {
                write!(f, "Excellon format error at line {line}: {detail}")
            }
            Self::RoundTripMismatch { detail } => {
                write!(f, "fabrication round-trip mismatch: {detail}")
            }
            Self::NonFinite { context } => write!(f, "non-finite value in {context}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::Io { path, source } => write!(f, "I/O error at `{path}`: {source}"),
        }
    }
}

impl std::error::Error for EdaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
