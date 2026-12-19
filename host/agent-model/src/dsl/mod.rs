//! The `.fmodel` declarative modeling language (Forge's own grammar).
//!
//! Line-oriented statements, `#` comments, lowercase identifiers, `|` pipes, unit-suffixed
//! numbers (`mm` default, `cm`, `m`, `in`, `deg`, `rad`) and simple arithmetic.

pub mod ast;
pub mod lexer;
pub mod parser;

pub use parser::parse;

/// File extension for scripts.
pub const SCRIPT_EXTENSION: &str = "fmodel";
