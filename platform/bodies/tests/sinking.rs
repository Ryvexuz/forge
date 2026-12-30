//! Small bodies that fall on wavy ground at 10 m/s do not get through it, hardly ever get deep into it,
//! and come to rest. `examples/surface_soak.rs` does it with many more of them, next to Box3D's counts.

#[path = "common/soak.rs"]
mod soak;

use soak::{Outcome, Wave, generation};

fn nobody_sinks(shape: usize) {
    for (rough, grid) in [(false, false), (false, true), (true, false), (true, true)] {
        let wave = Wave::new(rough, grid);
        let mut sum = Outcome::default();
        // Fewer than that on the rough one, and two of them by chance would be too many.
        for number in 0..if rough { 2 } else { 4 } {
            sum.add(&generation(&wave, shape, 14, number));
        }
        println!("rough {rough} grid {grid}: {sum:?}");
        assert_eq!((sum.through, sum.awake), (0, 0), "{sum:?}");
        // In Box3D one capsule or cylinder of 20 gets deeper than the first, and one of 80 than the second.
        assert!(sum.deep[0] * 100 <= sum.bodies, "{sum:?}");
        assert!(sum.deep[1] * 300 <= sum.bodies, "{sum:?}");
        assert_eq!(sum.deep[2], 0, "{sum:?}");
    }
}

#[test]
fn boxes_stay_on_the_ground() {
    nobody_sinks(0);
}

#[test]
fn capsules_stay_on_the_ground() {
    nobody_sinks(1);
}

#[test]
fn cylinders_stay_on_the_ground() {
    nobody_sinks(2);
}

#[test]
fn balls_stay_on_the_ground() {
    nobody_sinks(3);
}
