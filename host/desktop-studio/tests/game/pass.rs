//! You start behind the AI. You win only by being strictly ahead and still on
//! the track. The passing run rubs: Linux counted 54527 contacts. The 6 s brake
//! collision differed by 2.42 percent between Linux and Windows, so this longer
//! rub is allowed 8 percent, which still cannot be a clean race. Progress uses
//! the 0.25 m band where the cars are apart, and 0.35 m on the rubbing pass,
//! which leaves the measured 1.18 m lead intact.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn pass(input: &str, duration: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pass"))
        .args([
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--track",
            "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
            "--ai",
            "1",
            "--grid-gap",
            "8",
            "--duration",
            duration,
            "--input",
            input,
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/pass/ai.params",
        ])
        .output()
        .expect("run pass")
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
        .find(|l| l.starts_with("pass: ok "))
        .unwrap_or_else(|| panic!("no pass: ok line\n{text}"))
        .to_string()
}

fn car_line(text: &str, i: usize) -> &str {
    text.lines()
        .find(|l| l.starts_with(&format!("car {i} ")))
        .unwrap_or_else(|| panic!("no car {i}\n{text}"))
}

#[test]
fn a_late_offset_passes_the_ai_on_the_track() {
    let out = pass("../../domains/physics/crash-sim/scenarios/pass/late.input", "10");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the pass aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let summary = summary_line(&text);
    assert_eq!(
        field(&summary, "winner"),
        "0",
        "the player did not get ahead\n{text}"
    );
    let player = car_line(&text, 0);
    let ai = car_line(&text, 1);
    assert_eq!(
        field(player, "on"),
        "yes",
        "the pass left the track\n{text}"
    );
    assert_eq!(field(ai, "on"), "yes", "the AI left the track\n{text}");
    near(
        &text,
        "player progress_m",
        num(player, "progress_m"),
        106.522833,
        0.35,
    );
    near(
        &text,
        "ai progress_m",
        num(ai, "progress_m"),
        105.343648,
        0.35,
    );
    assert!(
        num(player, "progress_m") > num(ai, "progress_m") + 0.4,
        "the lead is under 0.4 m\n{text}"
    );
    let contacts: f64 = field(&summary, "contacts").parse().expect("contacts");
    let expect = 54527.0;
    let tol = expect * 0.08;
    assert!(
        (contacts - expect).abs() <= tol,
        "contacts={contacts} is outside the rubbing pass ({expect} ± 8%)\n{text}"
    );
}

#[test]
fn braking_from_behind_does_not_pass() {
    let out = pass("../../domains/physics/crash-sim/scenarios/pass/brake.input", "6");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the pass aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let summary = summary_line(&text);
    assert_eq!(
        field(&summary, "winner"),
        "1",
        "the AI did not keep the lead\n{text}"
    );
    assert_eq!(
        field(&summary, "contacts"),
        "0",
        "braking from behind should not touch\n{text}"
    );
    let player = car_line(&text, 0);
    assert_eq!(
        field(player, "on"),
        "yes",
        "the player left the track\n{text}"
    );
    near(
        &text,
        "player progress_m",
        num(player, "progress_m"),
        -28.0,
        0.05,
    );
    near(
        &text,
        "ai progress_m",
        num(car_line(&text, 1), "progress_m"),
        45.998120,
        0.25,
    );
}

#[test]
fn live_throttle_is_still_behind_after_two_seconds() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pass"))
        .args([
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--track",
            "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
            "--ai",
            "1",
            "--grid-gap",
            "8",
            "--live",
            "--duration",
            "2",
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/pass/ai.params",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pass");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut saw_obs = false;
    let mut lines = Vec::new();
    for line in stdout.lines() {
        let line = line.expect("stdout");
        if let Some(rest) = line.strip_prefix("obs ") {
            assert!(rest.starts_with("t="), "{line}");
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
        field(&summary, "winner"),
        "1",
        "two seconds was enough to pass\n{text}"
    );
    assert_eq!(field(&summary, "contacts"), "0", "the cars touched\n{text}");
    near(
        &text,
        "player progress_m",
        num(car_line(&text, 0), "progress_m"),
        -19.194223,
        0.05,
    );
    near(
        &text,
        "ai progress_m",
        num(car_line(&text, 1), "progress_m"),
        -11.194223,
        0.05,
    );
    assert!(
        (num(car_line(&text, 1), "progress_m") - num(car_line(&text, 0), "progress_m") - 8.0).abs()
            < 0.05,
        "the 8 m gap did not hold\n{text}"
    );
}

#[test]
fn a_bad_flag_is_refused() {
    let out = Command::new(env!("CARGO_BIN_EXE_pass"))
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
