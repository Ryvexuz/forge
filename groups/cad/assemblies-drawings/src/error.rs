use std::fmt;

#[derive(Debug)]
pub enum AsmError {
    InvalidSettings {
        detail: String,
    },
    InvalidInput {
        context: String,
        detail: String,
    },
    NonFinite {
        context: String,
    },
    OverConstrained {
        detail: String,
    },
    Unsolvable {
        residual_inf: f64,
        iterations: usize,
        detail: String,
    },
    UnderConstrainedComponent {
        component_index: usize,
        detail: String,
    },
    DegenerateGeometry {
        detail: String,
    },
    DxfFormat {
        line: usize,
        detail: String,
    },
    RoundTripMismatch {
        detail: String,
    },
    ResourceLimit {
        context: String,
    },
    UnsafePath {
        path: String,
        reason: String,
    },
    Io {
        path: String,
        source: std::io::Error,
    },
}

impl fmt::Display for AsmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::InvalidInput { context, detail } => {
                write!(f, "invalid input ({context}): {detail}")
            }
            Self::NonFinite { context } => write!(f, "non-finite value: {context}"),
            Self::OverConstrained { detail } => write!(f, "over-constrained assembly: {detail}"),
            Self::Unsolvable {
                residual_inf,
                iterations,
                detail,
            } => write!(
                f,
                "unsolvable assembly after {iterations} iterations (residual_inf={residual_inf:.3e}): {detail}"
            ),
            Self::UnderConstrainedComponent {
                component_index,
                detail,
            } => write!(
                f,
                "under-constrained component {component_index}: {detail}"
            ),
            Self::DegenerateGeometry { detail } => write!(f, "degenerate geometry: {detail}"),
            Self::DxfFormat { line, detail } => write!(f, "DXF format error at line {line}: {detail}"),
            Self::RoundTripMismatch { detail } => write!(f, "DXF round-trip mismatch: {detail}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::Io { path, source } => write!(f, "I/O error at `{path}`: {source}"),
        }
    }
}

impl std::error::Error for AsmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
