mod desktop;
mod fixtures;
mod large;
mod servers;

use code_editor::EditorConfig;
use std::process::ExitCode;

fn parse_args(args: &[String]) -> Result<(String, bool), String> {
    let mut case: Option<String> = None;
    let mut corrupt_query = false;
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--case" => {
                if case.is_some() {
                    return Err("duplicate --case argument".to_string());
                }
                i += 1;
                if i >= args.len() {
                    return Err(
                        "usage: editorcheck --case <large|rust-lsp|rust-lsp-corrupt|ll-lsp|desktop> [--corrupt-query]"
                            .to_string(),
                    );
                }
                case = Some(args[i].clone());
            }
            "--corrupt-query" => {
                corrupt_query = true;
            }
            other => {
                return Err(format!(
                    "unknown argument '{other}'; usage: editorcheck --case <large|rust-lsp|rust-lsp-corrupt|ll-lsp|desktop> [--corrupt-query]"
                ));
            }
        }
        i += 1;
    }
    let Some(case_name) = case else {
        return Err(
            "usage: editorcheck --case <large|rust-lsp|rust-lsp-corrupt|ll-lsp|desktop> [--corrupt-query]"
                .to_string(),
        );
    };
    if corrupt_query && case_name != "rust-lsp" && case_name != "rust-lsp-corrupt" {
        return Err("--corrupt-query is only valid with --case rust-lsp".to_string());
    }
    Ok((case_name, corrupt_query))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let (case, corrupt_query) = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(msg) => {
            eprintln!("NODE210 error: {msg}");
            return ExitCode::from(1);
        }
    };

    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("NODE210 error: failed to get cwd: {e}");
            return ExitCode::from(1);
        }
    };
    let config = match EditorConfig::discover_from_ancestors(&cwd) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("NODE210 config FAIL: {e}");
            return ExitCode::from(1);
        }
    };

    match case.as_str() {
        "large" => match large::run(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("NODE210 large FAIL: {e}");
                ExitCode::from(1)
            }
        },
        "rust-lsp" => match servers::run_rust_lsp(&config, corrupt_query) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("{msg}");
                ExitCode::from(1)
            }
        },
        "rust-lsp-corrupt" => match servers::run_rust_lsp(&config, true) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("{msg}");
                ExitCode::from(1)
            }
        },
        "ll-lsp" => match servers::run_ll_lsp(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                println!("{msg}");
                ExitCode::from(1)
            }
        },
        "desktop" => match desktop::run(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                println!("{msg}");
                ExitCode::from(1)
            }
        },
        other => {
            eprintln!("NODE210 error: unknown case '{other}'");
            ExitCode::from(1)
        }
    }
}
