mod desktop;
mod fixtures;
mod large;
mod servers;

use code_editor::EditorConfig;
use std::process::ExitCode;

fn parse_case(args: &[String]) -> Result<String, String> {
    if args.len() != 3 || args[1] != "--case" {
        return Err("usage: editorcheck --case <large|rust-lsp|ll-lsp|desktop>".to_string());
    }
    Ok(args[2].clone())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let case = match parse_case(&args) {
        Ok(c) => c,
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
        "rust-lsp" => match servers::run_rust_lsp(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                println!("{msg}");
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
