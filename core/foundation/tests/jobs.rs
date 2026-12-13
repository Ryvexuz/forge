use foundation::jobs::{GraphBuildError, TaskGraph, TaskOutcome, ThreadPool};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[test]
fn parallel_for_and_deterministic_reduce() {
    let pool = ThreadPool::new(4);
    let sum = Arc::new(AtomicUsize::new(0));
    let sum_ref = &sum;
    pool.parallel_for(200, |i| {
        sum_ref.fetch_add(i, Ordering::Relaxed);
    })
    .unwrap();
    assert_eq!(sum.load(Ordering::Relaxed), (0..200).sum::<usize>());

    // Non-associative fold proves deterministic index order.
    let reduced = pool
        .parallel_reduce(
            100,
            0_u64,
            |i| (i as u64) + 1,
            |acc, x| acc.wrapping_mul(131).wrapping_add(x),
        )
        .unwrap();
    let mut seq = 0_u64;
    for i in 0..100 {
        seq = seq.wrapping_mul(131).wrapping_add((i as u64) + 1);
    }
    assert_eq!(reduced, seq);
}

#[test]
fn parallel_for_reports_lowest_panicked_index() {
    let pool = ThreadPool::new(4);
    let err = pool.parallel_for(50, |i| {
        if i == 17 || i == 31 || i == 9 {
            panic!("boom at {i}");
        }
    });
    assert_eq!(err, Err(9));
}

#[test]
fn task_graph_refuses_cycles_and_skips_dependants_on_failure() {
    let mut cycle = TaskGraph::new();
    let a = cycle.add_task(|| Ok(()));
    let b = cycle.add_task(|| Ok(()));
    cycle.add_dependency(a, b).unwrap();
    assert_eq!(cycle.add_dependency(b, a), Err(GraphBuildError::CycleDetected));

    let pool = ThreadPool::new(4);
    let mut g = TaskGraph::new();
    let root_ok = g.add_task(|| Ok(()));
    let fail_task = g.add_task(|| Err(()));
    let skipped_child = g.add_task(|| Ok(()));
    let skipped_grandchild = g.add_task(|| Ok(()));
    let indep_ok = g.add_task(|| Ok(()));

    g.add_dependency(root_ok, fail_task).unwrap();
    g.add_dependency(fail_task, skipped_child).unwrap();
    g.add_dependency(skipped_child, skipped_grandchild).unwrap();
    g.add_dependency(root_ok, indep_ok).unwrap();

    let outcomes = g.run(&pool);
    assert_eq!(outcomes[root_ok.0], TaskOutcome::Succeeded);
    assert_eq!(outcomes[fail_task.0], TaskOutcome::Failed);
    assert_eq!(outcomes[skipped_child.0], TaskOutcome::Skipped);
    assert_eq!(outcomes[skipped_grandchild.0], TaskOutcome::Skipped);
    assert_eq!(outcomes[indep_ok.0], TaskOutcome::Succeeded);
}

#[test]
fn pool_survives_panics_without_poisoning_and_runs_subsequent_jobs() {
    let pool = ThreadPool::new(4);

    // 1. Trigger multiple panics inside parallel_for.
    let err = pool.parallel_for(64, |i| {
        if i == 11 || i == 42 {
            panic!("intentional worker panic at {i}");
        }
    });
    assert_eq!(err, Err(11));

    // 2. Subsequent parallel_for on the exact same pool must succeed cleanly.
    let sum = Arc::new(AtomicUsize::new(0));
    let sum_ref = &sum;
    pool.parallel_for(100, |i| {
        sum_ref.fetch_add(i, Ordering::Relaxed);
    })
    .expect("pool must remain healthy after parallel_for panic");
    assert_eq!(sum.load(Ordering::Relaxed), (0..100).sum::<usize>());

    // 3. Trigger a panic inside parallel_reduce, then verify subsequent parallel_reduce succeeds.
    let reduce_err = pool.parallel_reduce(
        40,
        0_usize,
        |i| {
            if i == 19 {
                panic!("intentional reduce panic");
            }
            i
        },
        |a, b| a + b,
    );
    assert_eq!(reduce_err, Err(19));

    let reduce_ok = pool
        .parallel_reduce(40, 0_usize, |i| i + 1, |a, b| a + b)
        .expect("pool must remain healthy after parallel_reduce panic");
    assert_eq!(reduce_ok, (1..=40).sum::<usize>());

    // 4. Trigger a panic inside TaskGraph, then verify subsequent TaskGraph on the same pool succeeds.
    let mut g1 = TaskGraph::new();
    let t_panic = g1.add_task(|| panic!("intentional TaskGraph panic"));
    let t_dep = g1.add_task(|| Ok(()));
    g1.add_dependency(t_panic, t_dep).unwrap();
    let out1 = g1.run(&pool);
    assert_eq!(out1[t_panic.0], TaskOutcome::Failed);
    assert_eq!(out1[t_dep.0], TaskOutcome::Skipped);

    let mut g2 = TaskGraph::new();
    let t_ok = g2.add_task(|| Ok(()));
    let out2 = g2.run(&pool);
    assert_eq!(out2[t_ok.0], TaskOutcome::Succeeded);
}

// Keep a regression in the blocking API from hanging the whole test binary.
// The driver owns the pool, including shutdown, so timeout never joins a stuck worker.
fn within_deadline(check: impl FnOnce() + Send + 'static) {
    use std::sync::mpsc::{self, RecvTimeoutError};
    let (tx, rx) = mpsc::channel();
    let driver = std::thread::spawn(move || {
        check();
        tx.send(()).unwrap();
    });
    if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(std::time::Duration::from_secs(5)) {
        panic!("nested jobs did not complete within five seconds");
    }
    driver.join().unwrap();
}

#[test]
fn one_worker_can_reduce_on_its_own_pool() {
    within_deadline(|| {
        let pool = ThreadPool::new(1);
        let result = pool.parallel_reduce(
            3,
            0,
            |i| pool.parallel_reduce(2, 0, |j| i + j, |a, b| a + b).unwrap(),
            |a, b| a + b,
        );
        assert_eq!(result, Ok(9));
    });
}

#[test]
fn saturated_workers_preserve_nested_reduction_order() {
    within_deadline(|| {
        let pool = ThreadPool::new(4);
        let barrier = std::sync::Barrier::new(pool.worker_count());
        // No parent can start its reduction until all workers are occupied.
        let result = pool.parallel_reduce(
            4,
            String::new(),
            |i| {
                barrier.wait();
                pool.parallel_reduce(
                    3,
                    String::new(),
                    |j| format!("{i}{j}"),
                    |acc, item| acc + &item,
                )
                .unwrap()
            },
            |acc, item| acc + &item,
        );
        assert_eq!(result.unwrap(), "000102101112202122303132");
    });
}

#[test]
fn nested_panics_report_lowest_index_finish_siblings_and_allow_reuse() {
    within_deadline(|| {
        let pool = ThreadPool::new(1);
        let calls = [const { AtomicUsize::new(0) }; 6];
        pool.parallel_for(1, |_| {
            let result = pool.parallel_reduce(
                calls.len(),
                0,
                |j| {
                    calls[j].fetch_add(1, Ordering::Relaxed);
                    assert!(j != 4 && j != 1, "nested panic at {j}");
                    j
                },
                |a, b| a + b,
            );
            assert_eq!(result, Err(1));
            assert_eq!(pool.parallel_reduce(3, 1, |j| j + 1, |a, b| a * b), Ok(6));
        })
        .unwrap();
        assert_eq!(calls.map(|c| c.into_inner()), [1; 6]);
        assert_eq!(pool.parallel_reduce(4, 0, |i| i * i, |a, b| a + b), Ok(14));
    });
}

#[test]
fn nested_task_graph_runs_dependencies_and_isolates_failure() {
    within_deadline(|| {
        let pool = Arc::new(ThreadPool::new(1));
        let worker_pool = pool.clone();
        let mut outer = TaskGraph::new();
        outer.add_task(move || {
            let mut inner = TaskGraph::new();
            let child_pool = worker_pool.clone();
            let failed = inner.add_task(|| Err(()));
            let skipped = inner.add_task(|| panic!("failed dependency ran"));
            let ok = inner.add_task(move || {
                assert_eq!(
                    child_pool.parallel_reduce(3, 0, |i| i + 2, |a, b| a + b),
                    Ok(9)
                );
                Ok(())
            });
            inner.add_dependency(failed, skipped).unwrap();
            let outcomes = inner.run(&worker_pool);
            assert_eq!(outcomes[failed.0], TaskOutcome::Failed);
            assert_eq!(outcomes[skipped.0], TaskOutcome::Skipped);
            assert_eq!(outcomes[ok.0], TaskOutcome::Succeeded);
            Ok(())
        });
        assert_eq!(outer.run(&pool), vec![TaskOutcome::Succeeded]);
    });
}

#[test]
fn another_pools_worker_still_dispatches_to_the_target_pool() {
    within_deadline(|| {
        let outer = ThreadPool::new(1);
        let target = ThreadPool::new(1);
        let caller = std::thread::current().id();
        let worker = target
            .parallel_reduce(1, caller, |_| std::thread::current().id(), |_, id| id)
            .unwrap();
        assert_ne!(worker, caller);
        outer
            .parallel_for(1, |_| {
                assert_ne!(std::thread::current().id(), worker);
                target
                    .parallel_for(2, |_| {
                        assert_eq!(std::thread::current().id(), worker);
                    })
                    .unwrap();
            })
            .unwrap();
    });
}
