//! Stands in for an image generator started as a subprocess, so the adapter
//! tests need no shell and run the same on Windows and Linux.
//!
//! `reply NEEDLES TEXT` prints TEXT if the request line contains every line of
//! NEEDLES. `fail CODE TEXT` prints TEXT to stderr and exits with CODE. The
//! first rule that applies wins. A request no rule covers exits with 3.
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut request = String::new();
    if !matches!(io::stdin().lock().read_line(&mut request), Ok(1..)) {
        return ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    for rule in args.chunks(3) {
        match rule {
            [verb, needles, text] if verb == "reply" => {
                if needles.lines().all(|needle| request.contains(needle)) {
                    return match writeln!(io::stdout(), "{text}") {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(_) => ExitCode::FAILURE,
                    };
                }
            }
            [verb, code, text] if verb == "fail" => {
                eprintln!("{text}");
                return ExitCode::from(code.parse::<u8>().expect("exit code"));
            }
            _ => panic!("bad rule {rule:?}"),
        }
    }
    eprintln!("unexpected request {request}");
    ExitCode::from(3)
}
