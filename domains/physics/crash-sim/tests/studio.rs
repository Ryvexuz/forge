//! Stage 11: open a project, run it, and look at it through the viewport.

use crash_sim::replay::Camera;
use crash_sim::studio::Studio;
use crash_sim::vec3::Vec3;
use crash_sim::Config;

#[test]
fn open_the_cube_run_it_and_see_it() {
    let mut studio = Studio::open("scenarios/cube.bsn", Config::default()).expect("open cube");
    let project = studio.project();
    assert!(project.path.ends_with("cube.bsn"), "{}", project.path);
    assert_eq!(project.nodes, 8);
    assert_eq!(project.beams, 28);

    studio.run(5).expect("five steps");
    let log = studio.log();
    assert_eq!(log.len(), 5);
    let y = |line: &str| -> f64 {
        line.split("min_y=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    let first = y(&log[0]);
    let last = y(&log[4]);
    assert!(last < first, "the cube did not drop: {first} -> {last}");
    assert!((first - last) > 0.001, "drop was {first} -> {last}");

    let camera = Camera::new(
        Vec3::new(0.0, 2.5, 6.0),
        Vec3::new(0.0, 2.5, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        64,
        64,
        60.0,
    )
    .unwrap();
    let frame = studio.viewport(&camera).unwrap();
    assert_eq!(frame.len(), 64 * 64 * 3);
    let lit = frame.chunks(3).filter(|p| p[0] == 255).count();
    assert!(lit > 0, "the viewport is empty");
}

#[test]
fn a_missing_project_is_refused() {
    let err = Studio::open("scenarios/no-such-project.bsn", Config::default());
    assert!(err.is_err(), "a missing file opened");
}
