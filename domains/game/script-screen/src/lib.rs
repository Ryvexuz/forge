//! The editor for game scripts, as a panel of Studio, and [`Scripts`], which knows what is wrong
//! in all of them.

mod project;

pub use project::{Scripts, is_error};
pub use script_check::{Place, Problem, Range, Severity};

/// The ending of script files.
pub const ENDING: &str = "luau";
