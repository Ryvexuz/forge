//! Focused CLI argument, help, and mutual-exclusivity tests for
//! `broadsword-studio --export-portable-project`.

use std::process::{Command, Output};

fn run_studio(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(args)
        .output()
        .expect("spawn broadsword-studio")
}

#[test]
fn help_documents_export_portable_project_and_retains_existing_options() {
    for flag in ["--help", "-h"] {
        let out = run_studio(&[flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains(
                "broadsword-studio --export-portable-project <source.bsproject> <new-folder>"
            ),
            "{flag}: {stdout}"
        );
        assert!(
            stdout.contains("--session <path.bssession>"),
            "{flag}: {stdout}"
        );
    }

    for flag in ["--help", "-h"] {
        let out = run_studio(&["--export-portable-project", flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains(
                "broadsword-studio --export-portable-project <source.bsproject> <new-folder>"
            ),
            "{flag}: {stdout}"
        );
    }
}

#[test]
fn export_portable_project_requires_exact_source_and_destination_arguments() {
    for args in [
        &["--export-portable-project"][..],
        &["--export-portable-project", "demo.bsproject"],
        &["--export-portable-project", "demo.bsproject", "out", "extra"],
        &["--export-portable-project", "", "out"],
        &["--export-portable-project", "demo.bsproject", ""],
    ] {
        let out = run_studio(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains(
                "Usage: broadsword-studio --export-portable-project <source.bsproject> <new-folder>"
            ),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn export_portable_project_is_mutually_exclusive_with_existing_cli_options() {
    for args in [
        &["--export-portable-project", "demo.bsproject", "out", "--play"][..],
        &[
            "--export-portable-project",
            "demo.bsproject",
            "out",
            "--session",
            "demo.bssession",
        ],
        &[
            "--export-portable-project",
            "demo.bsproject",
            "out",
            "--script",
            "edit.bs",
        ],
        &[
            "--export-portable-project",
            "demo.bsproject",
            "out",
            "--export-deliverables",
            "deliverables",
        ],
        &[
            "--export-portable-project",
            "demo.bsproject",
            "out",
            "--package-game",
            "game_pkg",
        ],
        &[
            "--export-portable-project",
            "demo.bsproject",
            "out",
            "--smoke-frames",
            "3",
        ],
        &["--export-portable-project", "demo.bsproject", "out", "-h"],
        &["--export-portable-project", "--help", "--play"],
        &["--play", "--export-portable-project", "demo.bsproject", "out"],
        &[
            "--session",
            "demo.bssession",
            "--export-portable-project",
            "demo.bsproject",
            "out",
        ],
        &[
            "--agent",
            "--export-portable-project",
            "demo.bsproject",
            "out",
        ],
        &["--help", "--export-portable-project"],
        &["--export-portable-project", "--session", "out"],
        &["--export-portable-project", "demo.bsproject", "--play"],
    ] {
        let out = run_studio(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("cannot be combined")
                && stderr.contains(
                    "Usage: broadsword-studio --export-portable-project <source.bsproject> <new-folder>"
                ),
            "{args:?}: {stderr}"
        );
    }
}
