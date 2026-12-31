//! A few worlds in which anything happens at random. `examples/fuzz.rs` does it for as long as one likes.

use threads::Pool;

use crate::fuzz_play::{Mode, play};

fn nothing_goes_wrong(mode: Mode, worlds: usize) {
    let all = Pool::new(3).each(worlds, |i| {
        std::panic::catch_unwind(|| play(1 + i as u64, 100, mode, Pool::one())).is_ok()
    });
    let bad: Vec<usize> = (0..worlds).filter(|&i| !all[i]).map(|i| 1 + i).collect();
    assert!(bad.is_empty(), "wrong with seeds {bad:?}");
}

#[test]
fn whatever_happens_the_world_holds_together() {
    nothing_goes_wrong(Mode::Plain, 24);
}

#[test]
fn whatever_happens_to_things_of_any_size_the_world_holds_together() {
    nothing_goes_wrong(Mode::Sizes, 24);
}

#[test]
fn whatever_number_comes_the_world_holds_together() {
    nothing_goes_wrong(Mode::Odd, 24);
}

#[test]
fn whatever_happens_it_is_the_same_with_any_number_of_threads() {
    for seed in 100..112 {
        for mode in [Mode::Plain, Mode::Odd] {
            let [one, three] = [1, 3].map(|threads| play(seed, 60, mode, Pool::new(threads)));
            assert_eq!(one, three, "seed {seed} {mode:?}");
        }
    }
}
