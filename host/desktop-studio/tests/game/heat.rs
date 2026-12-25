//! A lap you drive against the AI. The finish is a real start-line crossing after
//! the checkpoints. The brake run is the collision the sprint review measured:
//! holding the brake for 6 s. Linux counted 36400 contacts and Windows 37281,
//! 881 apart, 1.2 percent either side of the midpoint. The band is 3 percent of
//! that midpoint: it covers both counts and leaves a little room, and it does
//! not contain a clean race. Progress uses the same 0.25 m band as the sprint.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn heat(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_heat"))
        .args(args)
        .output()
        .expect("run heat")
}

fn common<'a>(input: &'a str, duration: &'a str, ai: &'a str) -> Vec<&'a str> {
    vec![
        "--body",
        "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
        "--track",
        "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
        "--ai",
        ai,
        "--laps",
        "1",
        "--grid-gap",
        "8",
        "--duration",
        duration,
        "--input",
        input,
        "--ai-params",
        "../../domains/physics/crash-sim/scenarios/heat/ai.params",
    ]
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|part| {
            part.strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
        })
        .unwrap_or_else(|| panic!("missing {key} in {line}"))
}

fn num(line: &str, key: &str) -> f64 {
    field(line, key)
        .parse()
        .unwrap_or_else(|_| panic!("bad {key} in {line}"))
}

fn near(text: &str, name: &str, got: f64, expect: f64, tol: f64) {
    assert!(
        (got - expect).abs() <= tol,
        "{name}={got} is more than {tol} away from {expect}\n{text}"
    );
}

fn summary_line(text: &str) -> String {
    text.lines()
        .find(|l| l.starts_with("heat: ok "))
        .unwrap_or_else(|| panic!("no heat: ok line\n{text}"))
        .to_string()
}

fn car_line(text: &str, i: usize) -> &str {
    text.lines()
        .find(|l| l.starts_with(&format!("car {i} ")))
        .unwrap_or_else(|| panic!("no car {i}\n{text}"))
}

#[test]
fn the_ai_finishes_the_lap_when_the_player_drives_off() {
    let out = heat(&common("../../domains/physics/crash-sim/scenarios/heat/straight.input", "40", "1"));
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the race aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let summary = summary_line(&text);
    assert_eq!(
        field(&summary, "reason"),
        "finish",
        "the race ended on the clock, not the line\n{text}"
    );
    assert_eq!(
        field(&summary, "winner"),
        "1",
        "winner was not the AI that crossed the line\n{text}"
    );
    assert_eq!(field(&summary, "contacts"), "0", "the cars touched\n{text}");
    let player = car_line(&text, 0);
    let ai = car_line(&text, 1);
    assert_eq!(
        field(player, "valid"),
        "0",
        "the straight drive counted a lap\n{text}"
    );
    assert_eq!(
        field(player, "finish_t"),
        "none",
        "the player has no finish time\n{text}"
    );
    assert_eq!(
        field(ai, "valid"),
        "1",
        "the AI did not complete a valid lap\n{text}"
    );
    near(&text, "finish_t", num(&summary, "finish_t"), 31.4029, 0.05);
    near(
        &text,
        "ai progress_m",
        num(ai, "progress_m"),
        0.002138,
        0.25,
    );
    near(
        &text,
        "player progress_m",
        num(player, "progress_m"),
        97.102361,
        0.5,
    );
}

#[test]
fn braking_for_six_seconds_is_the_measured_collision() {
    let out = heat(&common("../../domains/physics/crash-sim/scenarios/heat/brake.input", "6", "2"));
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the race aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let summary = summary_line(&text);
    assert_eq!(
        field(&summary, "reason"),
        "flag",
        "a brake should not complete a lap\n{text}"
    );
    assert_eq!(
        field(&summary, "winner"),
        "0",
        "winner={}\n{text}",
        field(&summary, "winner")
    );
    let contacts: i64 = field(&summary, "contacts").parse().expect("contacts");
    // Midpoint of the two measured counts, 36400 and 37281.
    let mid = 36840.5;
    let tol = mid * 0.03;
    assert!(
        (contacts as f64 - mid).abs() <= tol,
        "contacts={contacts} is outside {:.0}..={:.0}, the 6 s brake collision (Linux 36400, Windows 37281)\n{text}",
        mid - tol,
        mid + tol
    );
    near(
        &text,
        "car 0 progress_m",
        num(car_line(&text, 0), "progress_m"),
        7.855421,
        0.25,
    );
    near(
        &text,
        "car 1 progress_m",
        num(car_line(&text, 1), "progress_m"),
        6.080344,
        0.25,
    );
    near(
        &text,
        "car 2 progress_m",
        num(car_line(&text, 2), "progress_m"),
        3.681277,
        0.25,
    );
    assert!(
        num(car_line(&text, 0), "progress_m") > num(car_line(&text, 1), "progress_m"),
        "the pole car is not still ahead\n{text}"
    );
}

#[test]
fn live_throttle_keeps_the_grid_order() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_heat"))
        .args([
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--track",
            "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
            "--ai",
            "1",
            "--laps",
            "1",
            "--grid-gap",
            "8",
            "--live",
            "--duration",
            "2",
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/heat/ai.params",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn heat");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut saw_obs = false;
    let mut lines = Vec::new();
    for line in stdout.lines() {
        let line = line.expect("stdout");
        if let Some(rest) = line.strip_prefix("obs ") {
            assert!(rest.starts_with("t="), "{line}");
            assert!(rest.contains("valid="), "{line}");
            saw_obs = true;
            writeln!(stdin, "1 0 0").expect("control");
        } else {
            lines.push(line);
        }
    }
    let status = child.wait().expect("wait");
    let err = std::io::read_to_string(child.stderr.take().unwrap()).unwrap_or_default();
    let text = lines.join("\n");
    assert!(status.success(), "exit {status:?}\n{text}\n{err}");
    assert!(saw_obs, "no obs line\n{text}");
    let summary = summary_line(&text);
    assert_eq!(
        field(&summary, "reason"),
        "flag",
        "a 2 s run finished a lap\n{text}"
    );
    assert_eq!(
        field(&summary, "winner"),
        "0",
        "winner was not the player\n{text}"
    );
    assert_eq!(field(&summary, "contacts"), "0", "the cars touched\n{text}");
    near(
        &text,
        "car 0 progress_m",
        num(car_line(&text, 0), "progress_m"),
        -11.194223,
        0.05,
    );
    near(
        &text,
        "car 1 progress_m",
        num(car_line(&text, 1), "progress_m"),
        -19.194223,
        0.05,
    );
}

#[test]
fn a_bad_flag_is_refused() {
    let out = Command::new(env!("CARGO_BIN_EXE_heat"))
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
