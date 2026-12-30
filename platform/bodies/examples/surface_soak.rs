//! Drops small bodies on wavy ground, 1024 at a time, and counts how many sink in how deep:
//!
//!   surface_soak [generations of each] [threads] [only this ground and shape, like "rough mesh box"]
//!
//! Next to it stands what Box3D counts for as many bodies (its `soak_baseline.csv`, 250 generations).

#[path = "../tests/common/soak.rs"]
mod soak;

use std::time::Instant;

use soak::{LEVELS, Outcome, SHAPES, Wave, generation};
use threads::Pool;

/// For the broad wave and then for the rough one, for each of `SHAPES`.
const BOX3D: [[[f64; 4]; 4]; 2] = [
    [
        [1503.0, 218.0, 3.0, 0.0],
        [14507.0, 3488.0, 28.0, 0.0],
        [10859.0, 2193.0, 36.0, 0.0],
        [56.0, 0.0, 0.0, 0.0],
    ],
    [
        [2107.0, 535.0, 6.0, 0.0],
        [3603.0, 177.0, 1.0, 0.0],
        [3239.0, 726.0, 21.0, 0.0],
        [0.0, 0.0, 0.0, 0.0],
    ],
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, or| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let (generations, threads) = (number(0, 4), number(1, 4));
    let only = args.get(2).map_or("", |a| a);
    let pool = Pool::new(threads);
    println!("of 100,000 bodies: through, still awake, deeper than {LEVELS:?} slops (Box3D)");
    for (rough, wave) in ["broad", "rough"].into_iter().enumerate() {
        for ground in ["mesh", "grid"] {
            let surface = Wave::new(rough == 1, ground == "grid");
            for (s, shape) in SHAPES.into_iter().enumerate() {
                let name = format!("{wave} {ground} {shape}");
                if !name.contains(only) {
                    continue;
                }
                let begin = Instant::now();
                let all = pool.each(generations, |number| {
                    // Shapes take turns in Box3D's numbers.
                    generation(&surface, s, 32, (4 * number + s) as u32)
                });
                let mut sum = Outcome::default();
                all.iter().for_each(|one| sum.add(one));
                let per = |n: usize| 1e5 * n as f64 / sum.bodies as f64;
                let deep: Vec<String> = (sum.deep.iter().zip(BOX3D[rough][s]))
                    .map(|(&ours, theirs)| format!("{:.0} ({:.0})", per(ours), theirs / 2.56))
                    .collect();
                println!(
                    "{name:22} {:3.0} {:3.0}  {:52} deepest {:5.1}, {:4} steps, {:4.1} s",
                    per(sum.through),
                    per(sum.awake),
                    deep.join(", "),
                    sum.deepest,
                    sum.steps,
                    begin.elapsed().as_secs_f64()
                );
            }
        }
    }
}
