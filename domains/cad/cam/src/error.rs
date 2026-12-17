use std::fmt;

#[derive(Debug)]
pub enum CamError {
    InvalidSettings {
        detail: String,
    },
    InvalidInput {
        context: String,
        detail: String,
    },
    ImpossibleToolGeometry {
        detail: String,
    },
    NonFinite {
        context: String,
    },
    GougeDetected {
        x: f64,
        y: f64,
        z: f64,
        excess_mm: f64,
        detail: String,
    },
    RapidCrashDetected {
        x: f64,
        y: f64,
        z: f64,
        detail: String,
    },
    GcodeFormat {
        line: usize,
        detail: String,
    },
    VerificationFailed {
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

impl CamError {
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

    pub(crate) fn impossible_tool(detail: impl Into<String>) -> Self {
        Self::ImpossibleToolGeometry {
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

impl fmt::Display for CamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::InvalidInput { context, detail } => {
                write!(f, "invalid input ({context}): {detail}")
            }
            Self::ImpossibleToolGeometry { detail } => {
                write!(f, "impossible tool geometry: {detail}")
            }
            Self::NonFinite { context } => write!(f, "non-finite value in {context}"),
            Self::GougeDetected {
                x,
                y,
                z,
                excess_mm,
                detail,
            } => write!(
                f,
                "gouge detected at ({x:.4}, {y:.4}, {z:.4}), excess {excess_mm:.4} mm: {detail}"
            ),
            Self::RapidCrashDetected { x, y, z, detail } => {
                write!(
                    f,
                    "rapid crash detected at ({x:.4}, {y:.4}, {z:.4}): {detail}"
                )
            }
            Self::GcodeFormat { line, detail } => {
                write!(f, "G-code format error at line {line}: {detail}")
            }
            Self::VerificationFailed { detail } => write!(f, "verification failed: {detail}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::Io { path, source } => write!(f, "I/O error on `{path}`: {source}"),
        }
    }
}

impl std::error::Error for CamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
