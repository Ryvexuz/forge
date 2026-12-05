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
