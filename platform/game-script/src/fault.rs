//! Script errors as data: file, line, message and stack.

use std::fmt;

use mlua::Error;

use crate::host::EntityId;

/// Deep recursion would otherwise fill the report.
const MAX_STACK_LINES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// The file does not compile. No version of it that ran before is replaced.
    Syntax,
    /// The script made a mistake, for example it used a missing value.
    Error,
    /// More work in one step than [`crate::ScriptLimits::work_per_step`] allows.
    Budget,
    /// More memory than [`crate::ScriptLimits::memory_per_script`] allows.
    Memory,
    /// One call ran longer than [`crate::ScriptLimits::max_call_time`]. The only fault that
    /// depends on the speed of the computer.
    Stalled,
    /// Whoever runs a script for tools wants it to end, see [`crate::ToolHost::rest`].
    Stopped,
}

/// Why a script was stopped, or why it could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    /// The script of the entity. The error itself may sit in a module it uses, see `file`.
    pub script: String,
    pub entity: Option<EntityId>,
    /// What was running, for example `fixed_update`.
    pub hook: String,
    pub file: String,
    /// Counted from 1. Missing only if a file could not be loaded at all.
    pub line: Option<u32>,
    pub message: String,
    /// Innermost call first, each as `file:line in function 'name'`.
    pub stack: Vec<String>,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.file)?;
        if let Some(line) = self.line {
            write!(f, ":{line}")?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(entity) = self.entity {
            write!(f, " (entity {entity}, {})", self.hook)?;
        }
        for line in &self.stack {
            write!(f, "\n    at {line}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Fault {}

/// File and line of a place in a script such as `a.luau:3`.
fn place(text: &str) -> Option<(&str, u32)> {
    let (file, line) = text.rsplit_once(':')?;
    let is_script = file.ends_with(".luau") && !file.contains('\n');
    Some((file, line.parse().ok().filter(|_| is_script)?))
}

/// The calls in scripts that a traceback lists. Those in the engine are left out. The interpreter
/// writes them as `a.luau:3: in function 'f'`.
fn calls(trace: &str) -> Vec<(&str, u32, &str)> {
    trace
        .lines()
        .filter_map(|line| {
            let (at, what) = line.trim_start().split_once(": in ")?;
            let (file, line) = place(at)?;
            Some((file, line, what))
        })
        .collect()
}

impl Fault {
    /// `kind` is known when the runtime itself stopped the script.
    pub(crate) fn new(
        error: &Error,
        kind: Option<FaultKind>,
        script: &str,
        entity: Option<EntityId>,
        hook: &str,
    ) -> Self {
        // Errors of the game API arrive wrapped once per call they passed through. The innermost
        // one holds the message and the traceback closest to the mistake.
        let mut inner = error;
        let mut trace = "";
        loop {
            match inner {
                Error::CallbackError { traceback, cause } => {
                    trace = traceback;
                    inner = cause;
                }
                Error::BadArgument { cause, .. }
                    if matches!(**cause, Error::CallbackError { .. }) =>
                {
                    inner = cause;
                }
                _ => break,
            }
        }
        let text = match inner {
            Error::RuntimeError(text) | Error::MemoryError(text) => text.clone(),
            Error::SyntaxError { message, .. } => message.clone(),
            other => other.to_string(),
        };
        let (message, own_trace) = text
            .rsplit_once("\nstack traceback:")
            .unwrap_or((&text, ""));
        let mut stack = calls(own_trace);
        if stack.is_empty() {
            stack = calls(trace);
        }

        // `error` and the compiler put the place in front: `a.luau:3: message`.
        let prefixed = message.split_once(": ").and_then(|(at, rest)| {
            let (file, line) = place(at)?;
            Some((file, line, rest))
        });
        let (file, line, message) = match (prefixed, stack.first()) {
            (Some((file, line, rest)), _) => (file, Some(line), rest),
            (None, Some((file, line, _))) => (*file, Some(*line), message),
            (None, None) => (script, None, message),
        };
        let kind = kind.unwrap_or(match inner {
            Error::SyntaxError { .. } => FaultKind::Syntax,
            Error::MemoryError(_) => FaultKind::Memory,
            _ => FaultKind::Error,
        });
        Self {
            kind,
            script: script.to_owned(),
            entity,
            hook: hook.to_owned(),
            file: file.to_owned(),
            line,
            message: message.to_owned(),
            stack: stack
                .iter()
                .take(MAX_STACK_LINES)
                .map(|(file, line, what)| format!("{file}:{line} in {what}"))
                .collect(),
        }
    }
}
