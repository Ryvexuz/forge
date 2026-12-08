use core::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorError {
    ConfigError(String),
    OutOfBounds { offset: usize, len: usize },
    InvalidUtf8Boundary(usize),
    InvalidEncoding(String),
    InvalidRange { start: usize, end: usize },
    TooManyCursors { count: usize, max: usize },
    InsertTooLarge { bytes: usize, max: usize },
    NoTransactionToUndo,
    NoTransactionToRedo,
    HighlightError(String),
    LspFramingError(String),
    JsonError(String),
    ProtocolError(String),
    Timeout(String),
    ProcessError(String),
    BudgetExceeded(String),
    IoError(String),
    UnsupportedCase(String),
}

impl fmt::Display for EditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigError(msg) => write!(f, "config error: {msg}"),
            Self::OutOfBounds { offset, len } => {
                write!(f, "offset {offset} out of bounds for length {len}")
            }
            Self::InvalidUtf8Boundary(offset) => {
                write!(f, "offset {offset} is not a UTF-8 char boundary")
            }
            Self::InvalidEncoding(msg) => write!(f, "invalid encoding: {msg}"),
            Self::InvalidRange { start, end } => {
                write!(f, "invalid range [{start}, {end})")
            }
            Self::TooManyCursors { count, max } => {
                write!(f, "too many cursors: {count} exceeds max {max}")
            }
            Self::InsertTooLarge { bytes, max } => {
                write!(f, "insert size {bytes} bytes exceeds max {max}")
            }
            Self::NoTransactionToUndo => write!(f, "no transaction to undo"),
            Self::NoTransactionToRedo => write!(f, "no transaction to redo"),
            Self::HighlightError(msg) => write!(f, "highlight error: {msg}"),
            Self::LspFramingError(msg) => write!(f, "LSP framing error: {msg}"),
            Self::JsonError(msg) => write!(f, "JSON error: {msg}"),
            Self::ProtocolError(msg) => write!(f, "protocol error: {msg}"),
            Self::Timeout(msg) => write!(f, "timeout: {msg}"),
            Self::ProcessError(msg) => write!(f, "process error: {msg}"),
            Self::BudgetExceeded(msg) => write!(f, "budget exceeded: {msg}"),
            Self::IoError(msg) => write!(f, "I/O error: {msg}"),
            Self::UnsupportedCase(msg) => write!(f, "unsupported case: {msg}"),
        }
    }
}

impl std::error::Error for EditorError {}

impl From<std::io::Error> for EditorError {
    fn from(err: std::io::Error) -> Self {
        Self::IoError(err.to_string())
    }
}
