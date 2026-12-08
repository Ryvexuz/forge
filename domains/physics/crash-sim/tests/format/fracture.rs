//! Version 4 lines: `fail_force`, `weld` and `cut`. A file that uses none of them
//! still writes as the version it used before.

use super::*;
use crash_sim::format::{MAX_CUTS, MAX_WELDS};

fn v4(body: &str) -> String {
    format!("bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\n{body}")
}

#[test]
fn fail_force_round_trips_on_a_version_1_file() {
    let text = "bsn 1\nmaterial m stiffness 100 damping 0 yield_strain 0.01 break_strain 0.2 unload_return 0.5 fail_force 40\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\nbeam 0 1 m\n";
    let body = parse(text).unwrap();
    assert_eq!(body.materials[0].fail_force, Some(40.0));
    assert!(body.welds.is_empty());
    assert!(body.cuts.is_empty());
    assert_eq!(write(&body), text);
}

#[test]
fn version_4_without_a_weld_or_a_cut_writes_as_version_1() {
    let text = "bsn 4\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\n";
    let body = parse(text).unwrap();
    assert_eq!(
        write(&body),
        "bsn 1\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\n"
    );
}

#[test]
fn weld_and_cut_round_trip_and_a_weld_may_share_a_beams_nodes() {
    let text = v4(
        "beam 0 1 m\nweld 0 1 strength 500 stiffness 1000 damping 2\ncut 0 0 -1 0 0 1 radius 0.01 energy 12.5\n",
    );
    let body = parse(&text).unwrap();
    assert_eq!(write(&body), text);
    assert_eq!(parse(&write(&body)).unwrap(), body);
    assert_eq!(body.welds[0].damping, 2.0);
    assert_eq!(body.cuts[0].energy, 12.5);
}

#[test]
fn omitted_weld_damping_is_zero_and_an_explicit_zero_is_not_written() {
    let text = v4("weld 0 1 strength 10 stiffness 100\n");
    let body = parse(&text).unwrap();
    assert_eq!(body.welds[0].damping, 0.0);
    assert_eq!(write(&body), text);
    let explicit = v4("weld 0 1 strength 10 stiffness 100 damping 0\n");
    assert_eq!(write(&parse(&explicit).unwrap()), text);
}

#[test]
fn a_weld_or_a_cut_needs_version_4() {
    expect(
        &base("weld 0 1 strength 10 stiffness 100\n"),
        5,
        Some(1),
        "`weld` needs version 4: this file is `bsn 1`",
    );
    expect(
        "bsn 3\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\ncut 0 0 0 1 0 0 radius 0.1 energy 1\n",
        5,
        Some(1),
        "`cut` needs version 4: this file is `bsn 3`",
    );
}

#[test]
fn refuse_bad_fail_force() {
    let line = "bsn 1\nmaterial m stiffness 1 damping 0 fail_force 10 fail_force 11\nnode 0 0 0 0 mass 1\n";
    expect(line, 2, Some(48), "unexpected `fail_force`");
    let line = "bsn 1\nmaterial m stiffness 1 damping 0 fail_force 0\nnode 0 0 0 0 mass 1\n";
    expect(line, 2, Some(45), "fail_force 0 must be > 0");
    let line = "bsn 1\nmaterial m stiffness 1 damping 0 fail_force -3\nnode 0 0 0 0 mass 1\n";
    expect(line, 2, Some(45), "fail_force -3 must be > 0");
    let line = "bsn 1\nmaterial m stiffness 1 damping 0 fail_force nan\nnode 0 0 0 0 mass 1\n";
    expect(line, 2, Some(45), "not finite");
    let line = "bsn 1\nmaterial m stiffness 1 damping 0 fail_force 10 unload_return 0.5\nnode 0 0 0 0 mass 1\n";
    expect(line, 2, Some(48), "unexpected `unload_return`");
}

#[test]
fn refuse_bad_weld() {
    expect(
        &v4("weld 0 7 strength 1 stiffness 1\n"),
        5,
        Some(8),
        "missing node 7",
    );
    expect(
        &v4("weld 0 0 strength 1 stiffness 1\n"),
        5,
        Some(8),
        "to itself",
    );
    expect(
        &v4("node 2 0 0 0 mass 1\nweld 0 2 strength 1 stiffness 1\n"),
        6,
        Some(6),
        "zero-length weld",
    );
    expect(
        &v4("weld 0 1 strength 1 stiffness 1\nweld 1 0 strength 2 stiffness 2\n"),
        6,
        Some(6),
        "duplicate weld",
    );
    expect(
        &v4("weld 0 1 strength 0 stiffness 1\n"),
        5,
        Some(19),
        "strength 0 must be > 0",
    );
    expect(
        &v4("weld 0 1 strength 1 stiffness 1 damping -1\n"),
        5,
        Some(41),
        "damping -1 must be >= 0",
    );
}

#[test]
fn refuse_bad_cut() {
    expect(
        &v4("cut 0 0 0 0 0 0 radius 0.1 energy 1\n"),
        5,
        Some(5),
        "cut has zero length",
    );
    expect(
        &v4("cut 0 0 0 1 0 0 radius 0 energy 1\n"),
        5,
        Some(24),
        "radius 0 must be > 0",
    );
    expect(
        &v4("cut 0 0 0 1 0 0 radius 0.1 energy 0\n"),
        5,
        Some(35),
        "energy 0 must be > 0",
    );
    expect(
        &v4("cut 0 0 0 1 0 0 radius 0.1 energy 1\nweld 0 1 strength 1 stiffness 1\n"),
        6,
        Some(1),
        "after a later section",
    );
}

#[test]
fn too_many_welds_is_refused_by_name() {
    let mut lines = vec![
        "bsn 4".to_string(),
        "material m stiffness 1 damping 0".to_string(),
    ];
    for i in 0..=MAX_WELDS {
        lines.push(format!("node {i} {i} 0 0 mass 1"));
    }
    for i in 1..=MAX_WELDS + 1 {
        lines.push(format!("weld 0 {i} strength 1 stiffness 1"));
    }
    let text = lines.join("\n") + "\n";
    expect(&text, lines.len(), Some(1), "too many welds");
}

#[test]
fn too_many_cuts_is_refused_by_name() {
    let mut lines = vec![
        "bsn 4".to_string(),
        "material m stiffness 1 damping 0".to_string(),
        "node 0 0 0 0 mass 1".to_string(),
    ];
    for i in 0..=MAX_CUTS {
        let x = i as f64;
        lines.push(format!("cut {x} 0 0 {x} 1 0 radius 0.01 energy 1"));
    }
    let text = lines.join("\n") + "\n";
    expect(&text, lines.len(), Some(1), "too many cuts");
}
