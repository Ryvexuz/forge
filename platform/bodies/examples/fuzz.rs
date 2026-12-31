//! Plays with worlds at random, see `tests/common/fuzz.rs`, and says which of them went wrong:
//!
//!   fuzz [plain | far | sizes | odd | all] [worlds] [first seed] [steps] [threads]

#[path = "../tests/common/fuzz.rs"]
mod fuzz;

use std::panic::catch_unwind;

use fuzz::{MODES, play};
use threads::Pool;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let only = args.first().map_or("all", |a| a);
    let number = |i: usize, or| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let (worlds, first, steps) = (number(1, 1000), number(2, 1), number(3, 150));
    let pool = Pool::new(number(4, 4));
    let mut wrong = 0;
    for (name, mode) in MODES {
        if only != "all" && only != name {
            continue;
        }
        let all = pool.each(worlds, |i| {
            let seed = (first + i) as u64;
            catch_unwind(|| play(seed, steps, mode, Pool::one())).map_err(|_| seed)
        });
        let bad: Vec<u64> = all.iter().filter_map(|one| one.err()).collect();
        let fastest = all
            .iter()
            .flatten()
            .fold(0.0f32, |most, one| most.max(one.fastest));
        println!("{name}: {worlds} worlds, wrong with seeds {bad:?}, fastest {fastest} m/s");
        wrong += bad.len();
    }
    std::process::exit(i32::from(wrong > 0));
}
