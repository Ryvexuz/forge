use std::fs;
use std::path::Path;

use vector2d::scene::{SceneError, parse_scene, write_scene};

#[test]
fn scene_round_trip_byte_identical() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scene_v1.txt");
    let raw = fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let scene = parse_scene(&raw).unwrap();
    let written = write_scene(&scene);
    assert_eq!(written, raw);
}

#[test]
fn scene_rejects_unknown_version() {
    let bad = "schema=2\ncanvas,64,64,1,1,1,1\n";
    let err = parse_scene(bad).unwrap_err();
    assert_eq!(err, SceneError::UnsupportedSchema("2".to_owned()));
}

#[test]
fn scene_rejects_bad_lines() {
    assert_eq!(parse_scene("").unwrap_err(), SceneError::EmptyInput);
    assert!(matches!(
        parse_scene("schema=1\ncanvas,64,64,1,1\n").unwrap_err(),
        SceneError::WrongFieldCount { .. }
    ));
    assert!(matches!(
        parse_scene("schema=1\ncanvas,64,64,NaN,1,1,1\n").unwrap_err(),
        SceneError::InvalidNumber { .. }
    ));
    assert!(matches!(
        parse_scene("schema=1\ncanvas,64,64,1,1,1,1\nfill,bad\rname,solid:1:0:0:1,nonzero,1,none,1,0,0,1,0,0,M 0 0 L 1 1 Z\n")
            .unwrap_err(),
        SceneError::CarriageReturnInField { .. }
    ));
    assert!(matches!(
        parse_scene("schema=1\ncanvas,64,64,1,1,1,1\nfill,C:\\bad,solid:1:0:0:1,nonzero,1,none,1,0,0,1,0,0,M 0 0 L 1 1 Z\n")
            .unwrap_err(),
        SceneError::BackslashInName { .. }
    ));
}
