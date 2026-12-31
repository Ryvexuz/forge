//! Who does the work.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex};
use std::time::{Duration, Instant};

use threads::prelude::*;
use threads::{Pool, each, is_beside, scope, spawn_beside};

fn name() -> String {
    std::thread::current().name().unwrap_or("").to_owned()
}

/// Something that takes a while and depends on everything.
fn mixed(seed: usize) -> f64 {
    let turns = 50 + seed * 7919 % 2000;
    (0..turns).fold(seed as f64, |sum, i| {
        (sum * 1.000_1 + i as f64).sin() + sum * 0.5
    })
}

fn all_pools() -> [Pool; 6] {
    let [two, many] = [Pool::new(2), Pool::new(13)];
    let [shared, beside] = [Pool::shared(), Pool::beside()];
    [Pool::one(), Pool::new(1), two, many, shared, beside]
}

#[test]
fn results_are_the_same_whoever_does_it() {
    let expected: Vec<f64> = (0..500).map(mixed).collect();
    let sum = expected.iter().fold(0.0, |sum, one| sum * 0.9 + one);
    for pool in all_pools() {
        assert_eq!(pool.each(500, mixed), expected, "{pool:?}");
        assert_eq!(pool.map((0..500).collect(), mixed), expected, "{pool:?}");
        for grain in [0, 1, 32, 400] {
            let mut items: Vec<f64> = (0..500).map(|i| i as f64).collect();
            pool.change(&mut items, grain, |item| *item = mixed(*item as usize));
            assert_eq!(items, expected, "{pool:?}");
        }
        let reduced = pool.parallel_reduce(500, 0.0, mixed, |sum, one| sum * 0.9 + one);
        assert_eq!(reduced, Ok(sum), "{pool:?}");
        let mut parts = vec![0.0; 500];
        pool.scope(|scope| {
            for (at, part) in parts.chunks_mut(33).enumerate() {
                scope.spawn(move || {
                    for (i, out) in part.iter_mut().enumerate() {
                        *out = mixed(at * 33 + i);
                    }
                });
            }
        });
        assert_eq!(parts, expected, "{pool:?}");
        let nothing: Vec<f64> = pool.each(0, mixed);
        assert_eq!(nothing, []);
    }
}

#[test]
fn the_shared_pool_is_one_and_leaves_a_core() {
    let cores = std::thread::available_parallelism().unwrap().get();
    let size = Pool::shared().size();
    if std::env::var_os("FORGE_THREADS").is_none() {
        assert_eq!(size, (cores - 1).max(1));
    }
    let names = Mutex::new(BTreeSet::new());
    let note = |_: usize| {
        names.lock().unwrap().insert(name());
        std::thread::sleep(Duration::from_micros(200));
    };
    let begin = || {
        for _ in 0..5 {
            Pool::shared().each(100, note);
            // Libraries that use Rayon by themselves are in the same one.
            (0..100).into_par_iter().for_each(note);
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(begin);
        }
    });
    let names = names.into_inner().unwrap();
    assert!(names.len() <= size, "{names:?}");
    let own = names.iter().filter(|name| name.starts_with("compute "));
    assert_eq!(own.count(), names.len(), "{names:?}");
}

#[test]
fn threads_for_loading_compute_beside() {
    assert!(!is_beside());
    let shared = Pool::shared();
    let thread = spawn_beside("loads", move || {
        assert!(is_beside());
        assert_eq!(name(), "loads");
        // Whoever made it, on this thread the shared one means the other.
        assert_eq!(shared.size(), Pool::beside().size());
        assert!(shared.run(name).starts_with("beside "));
        // Whatever begins in there, stays in there.
        each(40, |_| {
            [name()]
                .into_iter()
                .chain(each(3, |_| name()))
                .collect::<Vec<_>>()
        })
    });
    let names = thread.unwrap().join().unwrap();
    let names: BTreeSet<String> = names.into_iter().flatten().collect();
    assert!(
        names.iter().all(|name| name.starts_with("beside ")),
        "{names:?}"
    );
    assert!(names.len() <= Pool::beside().size());
    let inside = Pool::beside().run(|| Pool::shared().each(20, |_| name()));
    assert!(
        inside.iter().all(|name| name.starts_with("beside ")),
        "{inside:?}"
    );
    assert!(Pool::default().run(name).starts_with("compute "));
}

/// The reason for two pools: a frame does not wait for what is unpacked beside it.
#[test]
fn long_work_beside_holds_nobody_up() {
    let begun = Barrier::new(2);
    let long = Duration::from_millis(400);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            Pool::beside().scope(|scope| {
                for _ in 0..Pool::beside().size() * 2 {
                    scope.spawn(|| std::thread::sleep(long));
                }
                begun.wait();
            });
        });
        begun.wait();
        let start = Instant::now();
        for _ in 0..20 {
            Pool::shared().each(64, mixed);
        }
        let took = start.elapsed();
        assert!(took < long, "{took:?}");
    });
}

#[test]
fn one_works_right_here() {
    let here = std::thread::current().id();
    let pool = Pool::one();
    let ids = pool.each(10, |_| std::thread::current().id());
    assert!(ids.iter().all(|id| *id == here));
    let mut items = [here; 10];
    pool.change(&mut items, 1, |id| *id = std::thread::current().id());
    assert_eq!(items, [here; 10]);
    // For libraries it has a single thread.
    assert_eq!(
        pool.run(|| (0..10)
            .into_par_iter()
            .map(|_| name())
            .collect::<BTreeSet<_>>())
            .len(),
        1
    );
    assert_eq!(pool.size(), 1);
}

#[test]
fn a_scope_borrows_and_ends_with_its_work() {
    let done = AtomicUsize::new(0);
    let here = std::thread::current().id();
    let result = scope(|scope| {
        assert_eq!(std::thread::current().id(), here);
        for i in 0..100 {
            let done = &done;
            scope.spawn(move || {
                std::thread::sleep(Duration::from_micros(i));
                done.fetch_add(1, Ordering::Relaxed);
            });
        }
        "made"
    });
    assert_eq!((result, done.into_inner()), ("made", 100));
}

#[test]
fn a_panic_comes_back_to_whoever_asked() {
    for pool in all_pools() {
        let broken = catch_unwind(AssertUnwindSafe(|| pool.each(50, |i| assert_ne!(i, 17))));
        assert!(broken.is_err(), "{pool:?}");
        let broken = catch_unwind(AssertUnwindSafe(|| {
            pool.scope(|scope| scope.spawn(|| panic!("on purpose")));
        }));
        assert!(broken.is_err(), "{pool:?}");
        assert_eq!(pool.each(3, |i| i), [0, 1, 2], "{pool:?}");
    }
}

/// Somebody who must not wait asks from time to time.
#[test]
fn later_says_when_it_is_done() {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let later = Pool::new(1).later(move || wait.recv().is_ok());
    assert!(!later.is_done());
    go.send(()).unwrap();
    while !later.is_done() {
        std::thread::yield_now();
    }
    assert!(later.wait());
    let never = Pool::one().later(|| 3);
    assert!(!never.is_done(), "nobody does it but who waits for it");
    assert_eq!(never.wait(), 3);
}

#[test]
fn work_that_nobody_waits_for_yet_goes_on_beside() {
    for pool in all_pools() {
        let all: Vec<_> = (0..200)
            .map(|i| pool.later(move || (i, mixed(i))))
            .collect();
        for (i, later) in all.into_iter().enumerate() {
            assert_eq!(later.wait(), (i, mixed(i)), "{pool:?}");
        }
        // A thread of the pool may wait for what another one has to do.
        let own = pool.clone();
        let inner = pool.run(move || own.later(|| mixed(3)).wait());
        assert_eq!(inner, mixed(3), "{pool:?}");
    }
    // It begins without anybody asking.
    let (tell, told) = std::sync::mpsc::channel();
    let later = Pool::new(1).later(move || tell.send(name()).unwrap());
    let done_by = told.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_ne!(done_by, name());
    later.wait();
}

#[test]
fn a_panic_reaches_whoever_waits() {
    for pool in all_pools() {
        let later = pool.later(|| panic!("no"));
        let asked = catch_unwind(AssertUnwindSafe(|| -> () { later.wait() }));
        assert!(asked.is_err(), "{pool:?}");
        assert_eq!(pool.each(3, |i| i), [0, 1, 2], "{pool:?}");
    }
}
