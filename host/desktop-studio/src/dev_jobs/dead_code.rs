//! The DEAD CODE action: compiler-reported unused items across the workspace,
//! listed with file and line. Cargo runs under the job's cancellable child.
use super::{DevCargoKind, DevCargoOutcome, output, process};
use crate::studio_shell::DevWorkspaceState;
use semantic_index::{RustWorkspaceIndex, WorkspaceDeadItem};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Cargo's JSON messages from one check pass.
const MAX_STDOUT: usize = 64 * 1024 * 1024;
const MAX_STDERR: usize = 64 * 1024;

pub(super) fn run(
    repo_root: &Path,
    process: &process::Process,
    cancelled: impl Fn() -> bool,
) -> Result<DevCargoOutcome, String> {
    let workspace = DevWorkspaceState::forge_workspace_dir(repo_root)?;
    // Forced warnings change compiler flags. A folder of their own keeps CHK,
    // TEST and CLIP from rebuilding everything afterwards.
    let shared = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("build"));
    let target = std::path::absolute(shared)
        .map_err(|e| e.to_string())?
        .join("dead-code");
    let found = RustWorkspaceIndex::load(&workspace).and_then(|index| {
        index.workspace_dead_code_with_runner(&target, None, |command| {
            capture(command, process, &cancelled)
        })
    });
    if cancelled() {
        return Err("command cancelled".into());
    }
    let (exit_code, report) = match found {
        Ok(items) => (0, report(&items)),
        Err(error) => (1, format!("dead code inspection failed\n{error}")),
    };
    let mut log = output::Log::cargo();
    log.push(process::Stream::Stdout, report.as_bytes());
    Ok(DevCargoOutcome {
        kind: DevCargoKind::DeadCode,
        exit_code,
        command: "cargo check --workspace [--tests] --force-warn=dead_code".into(),
        output: log.finish(),
    })
}

fn capture(
    command: &mut Command,
    process: &process::Process,
    cancelled: impl Fn() -> bool,
) -> Result<Output, String> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = process.run(command, cancelled, |stream, bytes| {
        match stream {
            process::Stream::Stdout => {
                if stdout.len() + bytes.len() > MAX_STDOUT {
                    return Err("cargo output exceeds the inspection limit".into());
                }
                stdout.extend_from_slice(bytes);
            }
            process::Stream::Stderr => {
                stderr.extend_from_slice(bytes);
                let excess = stderr.len().saturating_sub(MAX_STDERR);
                stderr.drain(..excess);
            }
        }
        Ok(())
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// A count, then two rows per item. The `-->` row is what JMP follows.
fn report(items: &[WorkspaceDeadItem]) -> String {
    let mut text = format!("dead code: {} unused item(s)\n", items.len());
    for item in items {
        let (line, column) = (item.line + 1, item.column + 1);
        text.push_str(&format!(
            "{}:{line}  {}\n  --> {}:{line}:{column}\n",
            item.file, item.message, item.file
        ));
    }
    text
}
