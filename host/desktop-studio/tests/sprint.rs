//! A race you drive against the AI. The cars do not touch in these scripts, so
//! the 3 s derby's platform gap (16 mm, one beam) is the scale used here: progress
//! within 0.25 m and speed within 0.2 m/s. That is many times the gap, and far
//! smaller than the 8 m grid spacing, so it cannot change who is ahead.

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn sprint(input: &str, duration: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sprint"))
        .args([
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--track",
            "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
            "--ai",
            "2",
            "--grid-gap",
            "8",
            "--duration",
            duration,
            "--input",
            input,
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/sprint/ai.params",
        ])
        .output()
        .expect("run sprint")
}

struct Car {
    progress: f64,
    speed: f64,
}

fn cars_and_summary(text: &str) -> (Vec<Car>, String) {
    let mut cars = Vec::new();
    let mut summary = String::new();
    for line in text.lines() {
        if line.starts_with("car ") {
            cars.push(Car {
                progress: num(line, "progress_m"),
                speed: num(line, "speed"),
            });
        } else if line.starts_with("sprint: ok ") {
            summary = line.to_string();
        }
    }
    (cars, summary)
}

fn num(line: &str, key: &str) -> f64 {
    line.split_whitespace()
        .find_map(|part| {
            part.strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
        })
        .unwrap_or_else(|| panic!("missing {key} in {line}"))
        .parse()
        .unwrap_or_else(|_| panic!("bad {key} in {line}"))
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|part| {
            part.strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
        })
        .unwrap_or_else(|| panic!("missing {key} in {line}"))
}

fn near(text: &str, name: &str, got: f64, expect: f64, tol: f64) {
    assert!(
        (got - expect).abs() <= tol,
        "{name}={got} is more than {tol} away from {expect}\n{text}"
    );
}

#[test]
fn full_throttle_puts_the_player_ahead() {
    let out = sprint("../../domains/physics/crash-sim/scenarios/sprint/throttle.input", "8");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the race aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let (cars, summary) = cars_and_summary(&text);
    assert_eq!(cars.len(), 3, "expected 3 cars\n{text}");
    let winner = field(&summary, "winner");
    assert_eq!(winner, "0", "winner={winner}, expected the player\n{text}");
    assert_eq!(
        field(&summary, "contacts"),
        "0",
        "the cars touched; this script is a clean run\n{text}"
    );
    let expect_p = [87.681888, 66.080411, 58.996794];
    let expect_v = [37.8108, 13.2697, 13.2994];
    for (i, car) in cars.iter().enumerate() {
        near(
            &text,
            &format!("car {i} progress_m"),
            car.progress,
            expect_p[i],
            0.25,
        );
        near(
            &text,
            &format!("car {i} speed"),
            car.speed,
            expect_v[i],
            0.2,
        );
    }
    assert!(
        cars[0].progress > cars[1].progress + 10.0,
        "the player is not clearly ahead\n{text}"
    );
}

#[test]
fn full_lock_hands_the_race_to_the_first_ai() {
    let out = sprint("../../domains/physics/crash-sim/scenarios/sprint/steer.input", "6");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the race aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let (cars, summary) = cars_and_summary(&text);
    assert_eq!(cars.len(), 3, "expected 3 cars\n{text}");
    let winner = field(&summary, "winner");
    assert_eq!(
        winner, "1",
        "winner={winner}, expected the first AI car\n{text}"
    );
    assert_eq!(field(&summary, "contacts"), "0", "the cars touched\n{text}");
    near(
        &text,
        "car 0 progress_m",
        cars[0].progress,
        -13.918212,
        0.25,
    );
    near(&text, "car 1 progress_m", cars[1].progress, 38.298321, 0.25);
    near(&text, "car 2 progress_m", cars[2].progress, 30.428029, 0.25);
    assert!(
        cars[1].progress > cars[0].progress + 20.0,
        "the AI did not pass the player\n{text}"
    );
}

#[test]
fn live_throttle_matches_the_scripted_order() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sprint"))
        .args([
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--track",
            "../../domains/physics/crash-sim/scenarios/tracks/oval.track",
            "--ai",
            "2",
            "--grid-gap",
            "8",
            "--live",
            "--duration",
            "2",
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/sprint/ai.params",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sprint");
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
    assert!(saw_obs, "no obs line was printed\n{text}");
    let (cars, summary) = cars_and_summary(&text);
    assert_eq!(
        field(&summary, "winner"),
        "0",
        "winner was not the player\n{text}"
    );
    assert_eq!(field(&summary, "contacts"), "0", "the cars touched\n{text}");
    near(
        &text,
        "car 0 progress_m",
        cars[0].progress,
        -11.194223,
        0.05,
    );
    near(
        &text,
        "car 1 progress_m",
        cars[1].progress,
        -19.194223,
        0.05,
    );
    near(
        &text,
        "car 2 progress_m",
        cars[2].progress,
        -27.194223,
        0.05,
    );
    assert!(
        (cars[0].progress - cars[1].progress - 8.0).abs() < 0.05,
        "the grid gap did not survive the start\n{text}"
    );
}

#[test]
fn a_bad_flag_is_refused() {
    let out = Command::new(env!("CARGO_BIN_EXE_sprint"))
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
