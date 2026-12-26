//! Its own test binary, so that no world has been made before the shapes.

use jolt_bridge::Shape;

#[test]
fn shapes_can_be_made_before_any_world() {
    let cube = Shape::cuboid([0.5; 3], 0.02).unwrap();
    let hull = Shape::hull(
        &[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        0.0,
    )
    .unwrap();
    assert!((cube.volume() - 1.0).abs() < 1e-3);
    assert!((hull.volume() - 1.0 / 6.0).abs() < 1e-3);
}
