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
