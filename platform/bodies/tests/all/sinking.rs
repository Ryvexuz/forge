//! Small bodies that fall on wavy ground at 10 m/s do not get through it, hardly ever get deep into it,
//! and come to rest. `examples/surface_soak.rs` does it with many more of them, next to Box3D's counts.

use threads::Pool;

use crate::soak::{Outcome, Wave, generation};

fn nobody_sinks(shape: usize) {
    for (rough, grid) in [(false, false), (false, true), (true, false), (true, true)] {
        let wave = Wave::new(rough, grid);
        let mut sum = Outcome::default();
        // Fewer than that on the rough one, and two of them by chance would be too many.
        let generations = if rough { 2 } else { 4 };
        let all = Pool::new(4).each(generations, |number| {
            generation(&wave, shape, 14, number as u32)
        });
        all.iter().for_each(|one| sum.add(one));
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

/// About one in a thousand may get deeper than four slops into broad waves. Counted for 100,000 of each it is 21
/// boxes and 41 capsules, in Box3D 587 and 5667. There were 727 and 262 when the sweep forgot corners
/// that came near in an earlier part of a step and did not look how deep the ends of what spins are.
fn hardly_any_sinks(shape: usize, generations: usize, most: usize) {
    let wave = Wave::new(false, false);
    let all = Pool::new(3).each(generations, |number| {
        generation(&wave, shape, 32, (4 * number + shape) as u32)
    });
    let mut sum = Outcome::default();
    all.iter().for_each(|one| sum.add(one));
    println!("{sum:?}");
    assert_eq!((sum.through, sum.awake), (0, 0), "{sum:?}");
    assert!(sum.deep[0] <= most, "{sum:?}");
}

#[test]
fn hardly_any_of_many_boxes_sinks_in() {
    hardly_any_sinks(0, 5, 5);
}

#[test]
fn hardly_any_of_many_capsules_sinks_in() {
    hardly_any_sinks(1, 8, 8);
}
