//! Structured modeling errors with source positions and one-line fix hints.

use std::fmt;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

/// Stable machine-readable error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    ParseError,
    UnknownName,
    UnknownFunction,
    UnknownKey,
    BadArgument,
    UnitError,
    KernelMismatch,
    RequiresBrep,
    RequiresMesh,
    KernelError,
    GateFailed,
    Unsupported,
    TxError,
    ExportError,
    PathRejected,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "parse_error",
            Self::UnknownName => "unknown_name",
            Self::UnknownFunction => "unknown_function",
            Self::UnknownKey => "unknown_key",
            Self::BadArgument => "bad_argument",
            Self::UnitError => "unit_error",
            Self::KernelMismatch => "kernel_mismatch",
            Self::RequiresBrep => "requires_brep",
            Self::RequiresMesh => "requires_mesh",
            Self::KernelError => "kernel_error",
            Self::GateFailed => "gate_failed",
            Self::Unsupported => "unsupported",
            Self::TxError => "tx_error",
            Self::ExportError => "export_error",
            Self::PathRejected => "path_rejected",
        }
    }
}

/// 1-based source position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

/// A modeling error. `stmt`/`pos` are filled in when the error comes from DSL source.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelError {
    pub code: ErrorCode,
    pub message: String,
    pub hint: Option<String>,
    pub pos: Option<Pos>,
    /// 1-based statement index within the request.
    pub stmt: Option<usize>,
    /// Invariant-gate findings, e.g. `"part: not a closed solid"`.
    pub gate: Vec<String>,
}

impl ModelError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            pos: None,
            stmt: None,
            gate: Vec::new(),
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn at(mut self, pos: Pos) -> Self {
        if self.pos.is_none() {
            self.pos = Some(pos);
        }
        self
    }

    pub fn in_stmt(mut self, stmt: usize) -> Self {
        if self.stmt.is_none() {
            self.stmt = Some(stmt);
        }
        self
    }

    /// The `{ ok:false, rolled_back, stmt, line, col, code, message, hint, gate }` payload.
    pub fn to_json(&self, rolled_back: bool) -> JsonValue {
        let mut e = vec![
            ("ok", JsonValue::Bool(false)),
            ("rolled_back", JsonValue::Bool(rolled_back)),
            ("code", JsonValue::String(self.code.as_str().into())),
            ("message", JsonValue::String(self.message.clone())),
        ];
        if let Some(s) = self.stmt {
            e.push(("stmt", JsonValue::Int(s as i64)));
        }
        if let Some(p) = self.pos {
            e.push(("line", JsonValue::Int(p.line as i64)));
            e.push(("col", JsonValue::Int(p.col as i64)));
        }
        if let Some(h) = &self.hint {
            e.push(("hint", JsonValue::String(h.clone())));
        }
        if !self.gate.is_empty() {
            e.push((
                "gate",
                JsonValue::Array(self.gate.iter().cloned().map(JsonValue::String).collect()),
            ));
        }
        json_obj(e)
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code.as_str())?;
        if let Some(p) = self.pos {
            write!(f, " at {}:{}", p.line, p.col)?;
        }
        if let Some(s) = self.stmt {
            write!(f, " (statement {s})")?;
        }
        write!(f, ": {}", self.message)?;
        for g in &self.gate {
            write!(f, "; gate: {g}")?;
        }
        if let Some(h) = &self.hint {
            write!(f, " (hint: {h})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ModelError {}

impl From<brep_kernel::error::CadError> for ModelError {
    fn from(e: brep_kernel::error::CadError) -> Self {
        ModelError::new(ErrorCode::KernelError, e.to_string())
    }
}
