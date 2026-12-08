use std::env;
use std::process::ExitCode;

use sim_studio::{FaultTarget, SimStudioApp};

fn parse_args<I>(mut args: I) -> Result<Option<FaultTarget>, String>
where
    I: Iterator<Item = String>,
{
    let _exe = args.next();
    let mut inject_fault = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--inject-fault" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "missing value after --inject-fault".to_string())?;
                let parsed = FaultTarget::parse(&raw).map_err(|e| e.to_string())?;
                inject_fault = Some(parsed);
            }
            "--help" | "-h" => {
                return Err(
                    "usage: sim-studio [--inject-fault <fem|cfd|multiphysics|block-sim|matrix-lang>]"
                        .to_string(),
                );
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(inject_fault)
}

fn main() -> ExitCode {
    let inject_fault = match parse_args(env::args()) {
        Ok(target) => target,
        Err(msg) => {
            eprintln!("sim_studio: error {msg}");
            return ExitCode::from(1);
        }
    };

    match SimStudioApp::run_all_benchmarks(inject_fault) {
        Ok(report) => {
            for b in &report.benchmarks {
                println!(
                    "benchmark={} status=ok ms={:.3} {}",
                    b.target, b.duration_ms, b.summary
                );
            }
            println!(
                "sim_studio: ok benchmarks={} passed={} total_ms={:.3}",
                report.benchmarks.len(),
                report.passed_count(),
                report.total_ms
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sim_studio: fail {err}");
            ExitCode::from(1)
        }
    }
}
