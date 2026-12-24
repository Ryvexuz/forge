//! Compare the cavity with every published Reynolds number we hold.
//! Usage: `ghia_check [cells] [upwind share]`, by default 128 and 0.
use cfd::ghia::{GHIA_CASES, compare_with_ghia};
use std::{process::ExitCode, thread};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let n = args.first().map_or(Ok(128), |a| a.parse());
    let upwind = args.get(1).map_or(Ok(0.0), |a| a.parse());
    let (Ok(n), Ok(upwind)) = (n, upwind) else {
        eprintln!("usage: ghia_check [cells] [upwind share]");
        return ExitCode::FAILURE;
    };
    // The cases are independent and each uses one core.
    let reports = thread::scope(|scope| {
        GHIA_CASES
            .iter()
            .map(|case| scope.spawn(move || compare_with_ghia(case, n, upwind, 1e-5, 200.0)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|run| run.join().expect("a cavity run panicked"))
            .collect::<Vec<_>>()
    });
    for report in reports {
        match report {
            Ok(r) => println!(
                "re={} grid={n} upwind={upwind} time={:.1} rate={:.1e} div={:.1e} u={:.5?} v={:.5?}",
                r.re, r.time, r.rate, r.max_div, r.u_error, r.v_error
            ),
            Err(e) => {
                eprintln!("ghia_check: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
