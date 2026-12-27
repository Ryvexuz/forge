//! A program has one shared pool, so this is a program of its own.

use threads::{Pool, for_frames};

#[test]
fn a_game_leaves_a_core_to_the_thread_that_draws() {
    let size = for_frames();
    if std::env::var_os("FORGE_THREADS").is_none() {
        assert_eq!(size, (num_cpus::get_physical() - 1).max(1));
    }
    assert_eq!(Pool::shared().size(), size);
    let threads = Pool::shared().run(rayon::current_num_threads);
    assert_eq!(threads, size);
    assert_eq!(for_frames(), size);
}
