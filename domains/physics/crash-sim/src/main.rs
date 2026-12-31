#[path = "cli/gltf.rs"]
mod gltf;
#[path = "cli/pipeline.rs"]
mod pipeline_cli;
#[path = "cli/pulse_run.rs"]
mod pulse_run;
use pulse_run::{pulse_params, run_pulse};
#[path = "cli/single_run.rs"]
mod single_run;
#[path = "cli/tune.rs"]
mod tune;

use crash_sim::{
    events_text, fracture_events_text, run_body_report, run_checked_with_contact,
    split_events_text, to_csv, to_csv_with_broken, Config,
};
use std::io::Write;
use std::process::exit;

use crash_sim::input::{self, DriveParams, DriveRun, Script};
use crash_sim::settle::{self, CarSetup, SettleParams};
use crash_sim::solver_implicit::{ImplicitEuler, M5_TOLERANCES};
use crash_sim::{collide, pulse, reference, Body};

fn write_all_flush(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn write_failure_message(e: &std::io::Error) -> String {
    format!("crash-sim: cannot write output: {e}")
}

fn emit(text: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    if let Err(e) = write_all_flush(&mut lock, text) {
        eprintln!("{}", write_failure_message(&e));
        exit(1);
    }
}

fn usage() -> ! {
    eprintln!("usage: crash-sim [--duration <s>] [--dt <s>] [--substeps <n>] [--drop-height <m>] [--gravity <m/s^2>] [--no-tilt] [--summary]");
    eprintln!("       crash-sim --body <file.bsn> [--duration <s>] [--dt <s>] [--substeps <n>] [--gravity <m/s^2>] [--summary] [--events]");
    eprintln!("       crash-sim ... --settle-report --settle-by <s> --settle-hold <s> --settle-speed <m/s> --energy-rise <J> --energy-gain <fraction>");
    eprintln!("       crash-sim --body <car.bsn> --input <file> [--duration <s>] [--slope-grip-frac <f>]");
    eprintln!("       crash-sim --body <car.bsn> --live [--dt <s>] [--substeps <n>] [--trajectory-v2]");
    eprintln!("       crash-sim --body <file.bsn> --pulse-report <ref>.pulse.csv ... [--pulse-csv <path>] [--timing] [--solver node-beam|m5|plateau]");
    eprintln!("       crash-sim (tune|gltf|pipeline) ...");
    exit(2)
}

#[derive(Default)]
struct PulseFlags {
    report: Option<String>,
    csv: Option<String>,
    timing: bool,
    solver: Option<String>,
    sensor: Option<String>,
    crush: Option<(String, String)>,
    cfc_shape: Option<f64>,
    cfc_int: Option<f64>,
    window: Option<f64>,
    threshold: Option<f64>,
    tail: Option<f64>,
    mass_tol: Option<f64>,
    speed_tol: Option<f64>,
    margin_dv: Option<f64>,
    margin_peak: Option<f64>,
    margin_peak_time: Option<f64>,
    margin_duration: Option<f64>,
    margin_olc: Option<f64>,
    margin_static: Option<f64>,
}

impl PulseFlags {
    fn any(&self) -> bool {
        self.report.is_some()
            || self.csv.is_some()
            || self.timing
            || self.solver.is_some()
            || self.sensor.is_some()
            || self.crush.is_some()
            || [
                self.cfc_shape,
                self.cfc_int,
                self.window,
                self.threshold,
                self.tail,
                self.mass_tol,
                self.speed_tol,
                self.margin_dv,
                self.margin_peak,
                self.margin_peak_time,
                self.margin_duration,
                self.margin_olc,
                self.margin_static,
            ]
            .iter()
            .any(Option::is_some)
    }
}

fn main() {
    let ai_args: Vec<String> = std::env::args().skip(1).collect();
    if ai_args.first().map(String::as_str) == Some("tune") {
        exit(tune::run_tune_cli(&ai_args[1..]));
    }
    if ai_args.first().map(String::as_str) == Some("gltf") {
        exit(gltf::run_gltf_cli(&ai_args[1..]));
    }
    if ai_args.first().map(String::as_str) == Some("pipeline") {
        exit(pipeline_cli::run_pipeline_cli(&ai_args[1..]));
    }
    single_run::run(std::env::args().skip(1));
}
