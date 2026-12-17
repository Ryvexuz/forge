//! Locating Rust tools (`cargo`, `rustc`, `rust-analyzer`, ...).
//!
//! When `rustup` is resolvable on `PATH`, a pinned toolchain is selected with
//! `rustup run <toolchain> <program>`. Without `rustup` the program is taken
//! from `PATH` directly and any requested toolchain name is ignored: whatever
//! `cargo`/`rustc` the system provides is used.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
};

/// How a Rust tool will be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolPlan {
    /// `rustup run <toolchain> <program>` with `rustup` found at this path.
    Rustup { rustup: PathBuf, toolchain: String },
    /// The program itself: its resolved `PATH` location, or the bare name when
    /// it is not on `PATH` (spawning then reports the missing tool).
    Direct { program: OsString },
}

/// True for names `rustup` accepts as a toolchain argument without them
/// being parsed as options or paths (`stable`, `1.85.0`, `nightly-2025-01-01`).
pub fn is_valid_toolchain_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Finds `program` (plus the platform executable suffix) in the given `PATH`
/// value. On Unix only files with an execute bit qualify.
pub(crate) fn find_on_path(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let file_name = if program.ends_with(std::env::consts::EXE_SUFFIX) {
        program.to_string()
    } else {
        format!("{program}{}", std::env::consts::EXE_SUFFIX)
    };
    std::env::split_paths(path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&file_name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Decides how to launch `program` given an explicit `PATH` value.
pub(crate) fn plan(program: &str, toolchain: Option<&str>, path: Option<&OsStr>) -> ToolPlan {
    if let Some(toolchain) = toolchain.filter(|t| is_valid_toolchain_name(t))
        && let Some(rustup) = find_on_path("rustup", path)
    {
        return ToolPlan::Rustup {
            rustup,
            toolchain: toolchain.to_string(),
        };
    }
    ToolPlan::Direct {
        program: find_on_path(program, path)
            .map(PathBuf::into_os_string)
            .unwrap_or_else(|| program.into()),
    }
}

/// True when `rustup` is resolvable on the process `PATH`.
pub(crate) fn rustup_available() -> bool {
    find_on_path("rustup", std::env::var_os("PATH").as_deref()).is_some()
}

/// Builds a command for a Rust tool.
///
/// * `toolchain = Some(tc)` and `rustup` on `PATH`: `rustup run <tc> <program>`.
/// * `toolchain = None`: `<program>` from `PATH` (a rustup proxy, if installed,
///   picks the default/override toolchain itself).
/// * `rustup` absent: `<program>` from `PATH`; the toolchain name is ignored.
///
/// Toolchain names that fail [`is_valid_toolchain_name`] are ignored so they
/// can never be parsed as `rustup` options; callers wanting a hard error
/// should validate first (as [`crate::RustWorkspaceIndex::cargo`] does).
pub fn rust_tool_command(program: &str, toolchain: Option<&str>) -> Command {
    match plan(program, toolchain, std::env::var_os("PATH").as_deref()) {
        ToolPlan::Rustup { rustup, toolchain } => {
            let mut cmd = Command::new(rustup);
            cmd.args(["run", &toolchain, program]);
            cmd
        }
        ToolPlan::Direct { program } => Command::new(program),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fake_tool(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    #[test]
    fn falls_back_to_path_program_when_rustup_is_absent() {
        let base = std::env::temp_dir().join(format!("si-toolchain-{}", std::process::id()));
        let with_rustup = base.join("with");
        let without = base.join("without");
        fs::create_dir_all(&with_rustup).unwrap();
        fs::create_dir_all(&without).unwrap();
        let rustup = fake_tool(&with_rustup, "rustup");
        let cargo_with = fake_tool(&with_rustup, "cargo");
        let cargo_without = fake_tool(&without, "cargo");

        let path_with = std::env::join_paths([&with_rustup]).unwrap();
        let path_without = std::env::join_paths([&without]).unwrap();

        assert_eq!(
            plan("cargo", Some("stable"), Some(&path_with)),
            ToolPlan::Rustup {
                rustup: rustup.clone(),
                toolchain: "stable".into()
            }
        );
        // No toolchain requested: the PATH program (rustup proxy) is used.
        assert_eq!(
            plan("cargo", None, Some(&path_with)),
            ToolPlan::Direct {
                program: cargo_with.into_os_string()
            }
        );
        // rustup absent: the toolchain request is ignored, PATH cargo is used.
        assert_eq!(
            plan("cargo", Some("stable"), Some(&path_without)),
            ToolPlan::Direct {
                program: cargo_without.clone().into_os_string()
            }
        );
        // Option-like toolchain names never reach rustup.
        assert_eq!(
            plan("cargo", Some("--install"), Some(&path_with)),
            ToolPlan::Direct {
                program: with_rustup
                    .join(format!("cargo{}", std::env::consts::EXE_SUFFIX))
                    .into_os_string()
            }
        );
        // Neither found: bare program name, spawn reports the failure.
        let empty = base.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let path_empty = std::env::join_paths([&empty]).unwrap();
        assert_eq!(
            plan("cargo", Some("stable"), Some(&path_empty)),
            ToolPlan::Direct {
                program: "cargo".into()
            }
        );
        assert_eq!(
            plan("cargo", None, None),
            ToolPlan::Direct {
                program: "cargo".into()
            }
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&rustup, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                find_on_path("rustup", Some(&path_with)),
                None,
                "not executable"
            );
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn toolchain_names_are_validated() {
        for ok in [
            "stable",
            "1.85.0",
            "nightly-2025-01-01",
            "stable-x86_64-unknown-linux-gnu",
        ] {
            assert!(is_valid_toolchain_name(ok), "{ok}");
        }
        for bad in ["", "--install", "../stable", "a b", "-x"] {
            assert!(!is_valid_toolchain_name(bad), "{bad}");
        }
    }
}
