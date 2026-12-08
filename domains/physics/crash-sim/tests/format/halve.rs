//! Version 4 `seam` lines. A file that does not use one still writes as before.

use super::*;

fn pair(extra: &str) -> String {
    format!(
        "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\nbeam 0 1 m\n{extra}"
    )
}

#[test]
fn a_seam_round_trips_and_a_file_with_only_a_seam_is_version_4() {
    let text = pair(
        "seam pull through 0.5 0 0 normal 1 0 0 strength 10\n\
seam side through 0.5 0 0 normal 1 0 0 energy 4\n\
seam roll through 0.5 0 0 normal 1 0 0 strength 10\n\
seam pole 0.5 0 -1 0.5 0 1 radius 0.1 energy 3 through 0.5 0 0 normal 1 0 0\n",
    );
    let body = parse(&text).unwrap();
    assert_eq!(body.seams.len(), 4);
    assert_eq!(body.seams[0].mode, crash_sim::format::SeamMode::Pull);
    assert_eq!(body.seams[1].mode, crash_sim::format::SeamMode::Side);
    assert_eq!(body.seams[1].energy, 4.0);
    assert_eq!(body.seams[3].mode, crash_sim::format::SeamMode::Pole);
    assert_eq!(body.seams[3].radius, 0.1);
    assert_eq!(write(&body), text);
    assert_eq!(parse(&write(&body)).unwrap(), body);
}

#[test]
fn a_seam_needs_version_4_and_comes_after_the_cuts() {
    expect(
        &base("seam pull through 0.5 0 0 normal 1 0 0 strength 10\n"),
        5,
        Some(1),
        "`seam` needs version 4: this file is `bsn 1`",
    );
    let late = pair("group g 0\nseam pull through 0.5 0 0 normal 1 0 0 strength 10\n");
    expect(&late, 7, Some(1), "after a later section");
}

#[test]
fn refuse_a_seam_that_is_not_a_split() {
    expect(
        &pair("seam twist through 0 0 0 normal 1 0 0 strength 1\n"),
        6,
        Some(6),
        "unknown seam mode `twist`",
    );
    expect(
        &pair("seam pull through 0 0 0 normal 0 0 0 strength 1\n"),
        6,
        None,
        "seam normal is the zero vector",
    );
    expect(
        &pair("seam pull through 0 0 0 normal 1 0 0 strength 0\n"),
        6,
        Some(47),
        "strength 0 must be > 0",
    );
    expect(
        &pair("seam pole 0 0 0 0 0 0 radius 0.1 energy 1 through 0 0 0 normal 1 0 0\n"),
        6,
        Some(11),
        "pole has zero length",
    );
    let one_side = "bsn 4\nmaterial m stiffness 1 damping 0\nnode 0 0 0 0 mass 1\nnode 1 1 0 0 mass 1\nbeam 0 1 m\nseam pull through 0 0 0 normal 0 1 0 strength 1\n";
    expect(one_side, 6, None, "one side has no node");
    let none = "bsn 4\nmaterial m stiffness 1 damping 0\nnode 0 0 0 -1 mass 1\nnode 1 0 0 1 mass 1\nseam pull through 0 0 0 normal 0 0 1 strength 1\n";
    expect(none, 5, None, "seam has no beam or weld across it");
}

#[test]
fn the_seventeenth_seam_is_refused() {
    let mut text = pair("");
    let line = "seam pull through 0.5 0 0 normal 1 0 0 strength 10\n";
    for _ in 0..16 {
        text.push_str(line);
    }
    parse(&text).unwrap();
    text.push_str(line);
    expect(&text, 22, Some(1), "too many seams");
}
