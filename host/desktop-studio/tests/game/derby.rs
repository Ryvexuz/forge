//! Stage 7 derby: damage from the solver, elimination, and a winner the player's script can change.

use std::process::Command;

fn derby(input: &str, duration: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_derby"))
        .args([
            "--arena",
            "../../domains/physics/crash-sim/scenarios/derby/arena.bsn",
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--ai",
            "3",
            "--input",
            input,
            "--duration",
            duration,
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/derby/ai.params",
        ])
        .output()
        .expect("run derby")
}

const ROUND: &str = "\
derby cars=4
car 0 crumple_m=0.152770 yielded=51 broken=0 score=0.157870 out=no
car 1 crumple_m=0.008680 yielded=11 broken=0 score=0.009780 out=no
car 2 crumple_m=0.117949 yielded=53 broken=0 score=0.123249 out=no
car 3 crumple_m=0.008679 yielded=11 broken=0 score=0.009779 out=no
derby: ok winner=3 score=0.009779 contacts=9006 impulse_kgmps=11180.144 player_x=7.9927 player_speed=9.0082
";

#[test]
fn the_round_eliminates_two_cars_and_names_a_winner() {
    let out = derby("../../domains/physics/crash-sim/scenarios/derby/player.input", "3");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    assert_eq!(text, ROUND, "the locked round changed");
    let again = derby("../../domains/physics/crash-sim/scenarios/derby/player.input", "3");
    assert_eq!(
        again.stdout,
        text.as_bytes(),
        "the same round was not deterministic"
    );
}

/// 15 s of the throttle script. The player brakes from 8 s, stays under 0.5 m/s
/// for 5 s after a real contact, and is out by the stop rule. Crush stays near
/// 0.20 m. Car 3, still in, wins.
///
/// The 3 s prefix of this script is still locked byte for byte, and that text
/// is the same on Windows, so the round agrees until the contact gets dense.
/// A refused sweep, motion bound or penetration rolls the substep back and
/// runs it as two half steps (`MultiSim::substep_or_split`), down to 1/65536.
/// Steer and heading go through `sin` and `cos` (`vehicle::Car` and the AI
/// driver), and those results are not the same bits on Linux and Windows.
/// One extra split is enough: the later contacts are a different history.
/// Release runs of this 15 s round:
///
/// | | out_t | player_x | player_speed | contacts | impulse |
/// |---|---|---|---|---|---|
/// | Linux | 14.0730 s | 16.5725 m | -0.5053 m/s | 126191 | 83913.655 |
/// | Windows (CI 46507835002) | 14.0780 s | 16.3158 m | -0.2295 m/s | 123880 | 83227.145 |
///
/// The knockout does not move. Both declare car 0 out on `stop` at 14.07 s,
/// leave the other three in, and give the win to car 3 at score 0.078758.
/// Crumple agrees to 0.5 mm and the scores to one yielded beam. Final position
/// and speed are the free drift after that split, 0.26 m and 0.28 m/s apart,
/// so they are not pinned. The 3 s lock is what would catch a contact change
/// that moved the round before the split.
///
/// Ignored in the debug suite: one debug run is about 15 minutes. CI runs this
/// test in release.
#[ignore = "15 s round; CI runs it in release"]
#[test]
fn a_stopped_car_is_out_and_the_round_finishes() {
    let out = derby("../../domains/physics/crash-sim/scenarios/derby/player.input", "15");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "the round aborted with exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let mut cars = Vec::new();
    let mut summary = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("car ") {
            cars.push(rest.to_string());
        } else if line.starts_with("derby: ok ") {
            summary = Some(line.to_string());
        }
    }
    assert_eq!(cars.len(), 4, "expected 4 car lines\n{text}");
    let summary = summary.unwrap_or_else(|| panic!("no derby: ok line\n{text}"));

    // First contact in this script is at 2.438 s, and the stop rule needs 5 s
    // under 0.5 m/s after that, so the player cannot be out before 7.438 s.
    // The round ends at 15 s.
    let player = &cars[0];
    let out_flag = field(player, "out");
    assert_eq!(
        out_flag, "yes",
        "car 0 out={out_flag}, expected yes from the 5 s stop\n{text}"
    );
    let rule = field(player, "rule");
    assert_eq!(
        rule, "stop",
        "car 0 rule={rule}, expected stop (crush stays under 0.5 m)\n{text}"
    );
    let out_t: f64 = field(player, "out_t").parse().expect("out_t");
    assert!(
        (7.438..=15.0).contains(&out_t),
        "car 0 out_t={out_t} is outside 7.438..=15 s\n{text}"
    );
    // Both release runs stop the player at 14.07 s (Linux 14.0730, Windows
    // 14.0780). 0.02 s covers that 5 ms gap. It is not the whole legal window.
    assert!(
        (14.05..=14.10).contains(&out_t),
        "car 0 out_t={out_t} is outside 14.05..=14.10 s\n{text}"
    );
    // Crumple of the two release runs agrees to 0.5 mm (car 1: Linux 0.149112,
    // Windows 0.149588), inside the 1 mm band around the Linux run. Score
    // allowance is 0.001, ten yielded beams: the platforms differ by one beam
    // on car 0 (Linux 0.204071, Windows 0.203971). Car 3 at 0.078758 cannot
    // trade places with car 1 near 0.154 inside that band.
    let expect_crumple = [0.195471, 0.149112, 0.201096, 0.070558];
    let expect_score = [0.204071, 0.154112, 0.210696, 0.078758];
    near(
        &text,
        "car 0 crumple_m",
        num(player, "crumple_m"),
        expect_crumple[0],
        0.001,
    );
    near(
        &text,
        "car 0 score",
        num(player, "score"),
        expect_score[0],
        0.001,
    );
    assert_eq!(field(player, "broken"), "0", "car 0 broke a beam\n{text}");
    for i in 1..4 {
        let line = &cars[i];
        let flag = field(line, "out");
        assert_eq!(flag, "no", "car {i} out={flag}, expected no\n{text}");
        near(
            &text,
            &format!("car {i} crumple_m"),
            num(line, "crumple_m"),
            expect_crumple[i],
            0.001,
        );
        near(
            &text,
            &format!("car {i} score"),
            num(line, "score"),
            expect_score[i],
            0.001,
        );
        assert_eq!(field(line, "broken"), "0", "car {i} broke a beam\n{text}");
    }

    let winner = field(&summary, "winner");
    assert_eq!(
        winner, "3",
        "winner={winner}, expected 3 (lowest score still in)\n{text}"
    );
    near(
        &text,
        "winner score",
        num(&summary, "score"),
        expect_score[3],
        0.001,
    );
    let contacts: u64 = field(&summary, "contacts").parse().expect("contacts");
    assert!(
        (100_000..150_000).contains(&contacts),
        "contacts={contacts}, expected 100000..150000 (Linux 126191, Windows 123880)\n{text}"
    );
    // Linux 83913.655, Windows 83227.145, 687 apart. The existing 1% band
    // (840) already covers both, so it stays.
    near(
        &text,
        "impulse_kgmps",
        num(&summary, "impulse_kgmps"),
        83913.655,
        840.0,
    );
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

#[test]
fn the_player_script_changes_where_car_0_ends() {
    let out = derby("../../domains/physics/crash-sim/scenarios/derby/coast.input", "1");
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        out.status.success(),
        "exit {:?}\n{text}\n{err}",
        out.status.code()
    );
    let line = text.lines().last().unwrap_or("");
    let x = line
        .split("player_x=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<f64>().ok())
        .expect(line);
    assert!(
        x < 0.0,
        "braking from x=-10 should not drive across the arena, player_x={x}"
    );
}

#[test]
fn live_brake_cuts_the_contact_sum() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_derby"))
        .args([
            "--arena",
            "../../domains/physics/crash-sim/scenarios/derby/arena.bsn",
            "--body",
            "../../domains/physics/crash-sim/scenarios/car_basic.bsn",
            "--ai",
            "3",
            "--live",
            "--duration",
            "3",
            "--ai-params",
            "../../domains/physics/crash-sim/scenarios/derby/ai.params",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn derby");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut lines = Vec::new();
    for line in stdout.lines() {
        let line = line.expect("stdout");
        if let Some(rest) = line.strip_prefix("obs ") {
            assert!(rest.starts_with("t="), "{line}");
            writeln!(stdin, "0 1 0").expect("control");
        } else {
            lines.push(line);
        }
    }
    let status = child.wait().expect("wait");
    let err = std::io::read_to_string(child.stderr.take().unwrap()).unwrap_or_default();
    assert!(status.success(), "exit {status:?}\n{lines:?}\n{err}");
    let text = lines.join("\n") + "\n";
    assert_eq!(
        text,
        "\
derby cars=4
car 0 crumple_m=0.001830 yielded=0 broken=0 score=0.001830 out=no
car 1 crumple_m=0.008680 yielded=11 broken=0 score=0.009780 out=no
car 2 crumple_m=0.008679 yielded=11 broken=0 score=0.009779 out=no
car 3 crumple_m=0.008679 yielded=12 broken=0 score=0.009879 out=no
derby: ok winner=0 score=0.001830 contacts=0 impulse_kgmps=0.000 player_x=-10.0000 player_speed=0.0000
"
    );
}

#[test]
fn a_bad_flag_is_refused() {
    let out = Command::new(env!("CARGO_BIN_EXE_derby"))
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
