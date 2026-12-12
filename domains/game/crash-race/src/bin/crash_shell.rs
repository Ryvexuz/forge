//! Headless line-oriented game shell (`crash-race`).

use std::io::BufReader;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let mut in_lock = BufReader::new(stdin.lock());
    let mut out_lock = stdout.lock();
    let mut err_lock = stderr.lock();
    let code = crash_race::shell::run(&args, &mut in_lock, &mut out_lock, &mut err_lock);
    ExitCode::from(code as u8)
}
