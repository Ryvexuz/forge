//! `forge-model` binary: see [`agent_model::cli::USAGE`].

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(agent_model::cli::run(&args));
}
