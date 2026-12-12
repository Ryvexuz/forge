//! Host L3 composition CLI combining `crash-race` (game), `crash-sim` (physics), and
//! `crash_agent` (JSON-RPC/MCP).

use desktop_studio::{crash_agent, crash_race_host};
use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("agent") {
        exit(crash_agent::run_cli(&args[1..]));
    }
    if args.iter().any(|a| a == "--shell") {
        exit(crash_race::shell::run(
            &args,
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
            &mut std::io::stderr(),
        ));
    }
    if args.iter().any(|a| a == "--host" || a == "--join")
        && !args.iter().any(|a| a == "--input2")
    {
        exit(crash_race_host::cli_net_peer::run_peer_cli(&args));
    }
    if crash_race_host::cli_net_race::wants_reference(&args) {
        exit(crash_race_host::cli_net_race::run_reference_cli(&args));
    }
    if args.iter().any(|a| a == "--ai") {
        exit(crash_race_host::cli_ai_race::run_ai_cli(&args));
    }
    if args.iter().any(|a| a == "--track" || a == "--grid-slot" || a == "--grid-gap") {
        exit(crash_race_host::cli_race::run_track_cli(&args));
    }
    eprintln!("usage: crash-race-cli (agent | --shell | --host | --join | --input2 | --ai | --track) ...");
    exit(2);
}
