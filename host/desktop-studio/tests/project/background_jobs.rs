use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use desktop_studio::background_jobs::{
    BackgroundComputePool, DEFAULT_MAX_CONCURRENT_JOBS, DEFAULT_MAX_FINISHED_JOBS,
};

const TIMEOUT: Duration = Duration::from_secs(10);

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        thread::sleep(Duration::from_millis(2));
    }
}

struct DropSignal(Option<mpsc::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

#[test]
fn default_pool_limits_and_error_result_handling() {
    let mut pool = BackgroundComputePool::new();
    assert_eq!(pool.max_concurrent(), DEFAULT_MAX_CONCURRENT_JOBS);
    assert_eq!(pool.max_finished_jobs(), DEFAULT_MAX_FINISHED_JOBS);
    assert_eq!(pool.active_count(), 0);
    assert_eq!(pool.running_count(), 0);
    assert_eq!(pool.queued_count(), 0);
    assert_eq!(pool.finished_count(), 0);
    assert_eq!(pool.total_count(), 0);

    let err_id = pool
        .spawn_job("failing-job", |ctx| {
            ctx.set_progress(0.5, "halfway");
            Err("disk full".to_string())
        })
        .expect("spawn failing job");
    let info = pool.take_job(err_id).expect("take failing job").wait();
    assert!(info.completed);
    assert!(!info.succeeded);
    assert!((info.progress - 1.0).abs() < f32::EPSILON);
    assert_eq!(info.summary, "error: disk full");
    assert_eq!(pool.total_count(), 0);
}

#[test]
fn panicking_job_reports_failure_and_releases_concurrency_slot() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);

    let p1 = pool
        .spawn_job("panic-str", |ctx| {
            ctx.set_progress(0.25, "working before panic");
            panic!("shader compile exploded");
        })
        .expect("spawn panic-str");

    let p2 = pool
        .spawn_job("panic-string", |_ctx| {
            let mesh_id = 42;
            panic!("mesh {mesh_id} topology invalid");
        })
        .expect("spawn panic-string");

    let p3 = pool
        .spawn_job("panic-non-string", |_ctx| {
            std::panic::panic_any(99_u32);
        })
        .expect("spawn panic-non-string");

    let ok_after = pool
        .spawn_job("after-panics", |_ctx| Ok("slot recovered".to_string()))
        .expect("spawn after-panics");

    let results = pool.join_all();
    assert_eq!(results.len(), 4);

    let r1 = results.iter().find(|r| r.job_id == p1).expect("p1 result");
    assert!(r1.completed && !r1.succeeded, "{r1:?}");
    assert!((r1.progress - 1.0).abs() < f32::EPSILON);
    assert!(
        r1.summary.contains("panic") && r1.summary.contains("shader compile exploded"),
        "unexpected summary: {}",
        r1.summary
    );

    let r2 = results.iter().find(|r| r.job_id == p2).expect("p2 result");
    assert!(r2.completed && !r2.succeeded, "{r2:?}");
    assert!(
        r2.summary.contains("panic") && r2.summary.contains("mesh 42 topology invalid"),
        "unexpected summary: {}",
        r2.summary
    );

    let r3 = results.iter().find(|r| r.job_id == p3).expect("p3 result");
    assert!(r3.completed && !r3.succeeded, "{r3:?}");
    assert!(
        r3.summary.contains("panic"),
        "unexpected summary: {}",
        r3.summary
    );

    let r_ok = results
        .iter()
        .find(|r| r.job_id == ok_after)
        .expect("ok result");
    assert!(r_ok.completed && r_ok.succeeded, "{r_ok:?}");
    assert_eq!(r_ok.summary, "slot recovered");

    assert_eq!(pool.running_count(), 0);
    assert_eq!(pool.queued_count(), 0);
    assert_eq!(pool.active_count(), 0);

    // Also verify a taken panicking job reports failure cleanly and releases its slot.
    let taken_panic = pool
        .spawn_job("taken-panic", |_ctx| panic!("detached boom"))
        .expect("spawn taken panic");
    let info = pool.take_job(taken_panic).expect("take panic job").wait();
    assert!(info.completed && !info.succeeded, "{info:?}");
    assert!(info.summary.contains("detached boom"), "{}", info.summary);
    assert_eq!(pool.running_count(), 0);

    let follow_up = pool
        .spawn_job("follow-up", |_ctx| Ok("healthy".to_string()))
        .expect("spawn follow-up");
    let follow_info = pool.take_job(follow_up).expect("take follow-up").wait();
    assert!(follow_info.completed && follow_info.succeeded);
    assert_eq!(follow_info.summary, "healthy");
}

#[test]
fn concurrency_cap_holds_under_burst_and_queued_jobs_run_in_fifo_order() {
    // 1. Strict FIFO ordering with max_concurrent = 1.
    let mut fifo_pool = BackgroundComputePool::with_max_concurrent(1);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let first_id = fifo_pool
        .spawn_job("blocker", move |_ctx| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok("blocker-done".to_string())
        })
        .expect("spawn blocker");

    started_rx.recv_timeout(TIMEOUT).expect("blocker started");

    let order = Arc::new(Mutex::new(Vec::new()));
    let mut queued_ids = Vec::new();
    for idx in 1..=8usize {
        let order_ref = Arc::clone(&order);
        let id = fifo_pool
            .spawn_job(format!("queued-{idx}"), move |_ctx| {
                order_ref.lock().unwrap().push(idx);
                Ok(format!("done-{idx}"))
            })
            .expect("spawn queued");
        queued_ids.push(id);
    }

    assert_eq!(fifo_pool.running_count(), 1);
    assert_eq!(fifo_pool.queued_count(), 8);
    assert_eq!(fifo_pool.active_count(), 9);
    for &id in &queued_ids {
        let info = fifo_pool.job_info(id).expect("queued info");
        assert!(!info.completed);
        assert_eq!(info.summary, "queued");
    }

    release_tx.send(()).unwrap();
    let results = fifo_pool.join_all();
    assert_eq!(results.len(), 9);
    assert!(results.iter().all(|r| r.completed && r.succeeded));
    assert!(results.iter().any(|r| r.job_id == first_id));
    assert_eq!(*order.lock().unwrap(), vec![1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(fifo_pool.running_count(), 0);
    assert_eq!(fifo_pool.queued_count(), 0);

    // 2. Burst submission under max_concurrent = 3 never exceeds the cap and uses all 3 slots.
    let cap = 3usize;
    let total_jobs = 24usize;
    let mut burst_pool = BackgroundComputePool::with_max_concurrent(cap);
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let first_wave_barrier = Arc::new(Barrier::new(cap));

    for idx in 0..total_jobs {
        let in_flight = Arc::clone(&in_flight);
        let peak = Arc::clone(&peak_in_flight);
        let barrier = Arc::clone(&first_wave_barrier);
        burst_pool
            .spawn_job(format!("burst-{idx}"), move |_ctx| {
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                if idx < cap {
                    barrier.wait();
                } else {
                    thread::sleep(Duration::from_millis(2));
                }
                in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok(format!("burst-{idx}-ok"))
            })
            .expect("spawn burst job");
    }

    assert!(burst_pool.running_count() <= cap);
    let burst_results = burst_pool.join_all();
    assert_eq!(burst_results.len(), total_jobs);
    assert!(burst_results.iter().all(|r| r.completed && r.succeeded));
    assert_eq!(peak_in_flight.load(Ordering::SeqCst), cap);
    assert_eq!(in_flight.load(Ordering::SeqCst), 0);
    assert_eq!(burst_pool.running_count(), 0);
    assert_eq!(burst_pool.queued_count(), 0);
}

#[test]
fn increasing_max_concurrent_starts_queued_jobs_immediately() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (b1_started_tx, b1_started_rx) = mpsc::channel();
    let (b1_release_tx, b1_release_rx) = mpsc::channel();

    let _b1 = pool
        .spawn_job("slot-1", move |_ctx| {
            b1_started_tx.send(()).unwrap();
            b1_release_rx.recv().unwrap();
            Ok("slot-1-done".to_string())
        })
        .expect("spawn slot-1");
    b1_started_rx.recv_timeout(TIMEOUT).expect("slot-1 started");

    let (q1_done_tx, q1_done_rx) = mpsc::channel();
    let (q2_done_tx, q2_done_rx) = mpsc::channel();
    let _q1 = pool
        .spawn_job("queued-1", move |_ctx| {
            q1_done_tx.send(()).unwrap();
            Ok("q1".to_string())
        })
        .expect("spawn q1");
    let _q2 = pool
        .spawn_job("queued-2", move |_ctx| {
            q2_done_tx.send(()).unwrap();
            Ok("q2".to_string())
        })
        .expect("spawn q2");

    assert_eq!(pool.queued_count(), 2);

    // Raise cap while slot-1 is still blocked: queued jobs should run and finish immediately.
    pool.set_max_concurrent(3);
    q1_done_rx.recv_timeout(TIMEOUT).expect("q1 ran");
    q2_done_rx.recv_timeout(TIMEOUT).expect("q2 ran");
    assert_eq!(pool.queued_count(), 0);

    b1_release_tx.send(()).unwrap();
    let results = pool.join_all();
    assert!(results.iter().all(|r| r.completed && r.succeeded));
}

#[test]
fn finished_jobs_are_pruned_according_to_retention_policy() {
    let mut pool = BackgroundComputePool::with_limits(2, 3);
    assert_eq!(pool.max_finished_jobs(), 3);

    // Keep one active running job on slot 1 throughout pruning to ensure active jobs are never pruned.
    let (active_started_tx, active_started_rx) = mpsc::channel();
    let (active_release_tx, active_release_rx) = mpsc::channel();
    let active_id = pool
        .spawn_job("long-active", move |_ctx| {
            active_started_tx.send(()).unwrap();
            active_release_rx.recv().unwrap();
            Ok("active-done".to_string())
        })
        .expect("spawn active");
    active_started_rx
        .recv_timeout(TIMEOUT)
        .expect("active started");

    // Run 7 fast jobs sequentially on slot 2.
    let mut fast_ids = Vec::new();
    for idx in 0..7usize {
        let id = pool
            .spawn_job(format!("fast-{idx}"), move |_ctx| Ok(format!("ok-{idx}")))
            .expect("spawn fast");
        wait_until("fast job finishes", || {
            pool.job_info(id).is_none_or(|info| info.completed)
        });
        fast_ids.push(id);
    }

    // Active job + at most 3 most recently finished jobs remain visible.
    assert_eq!(pool.active_count(), 1);
    assert_eq!(pool.finished_count(), 3);
    assert_eq!(pool.total_count(), 4);
    assert!(
        pool.job_info(active_id).is_some_and(|i| !i.completed),
        "active job must not be pruned"
    );

    for &old_id in &fast_ids[0..4] {
        assert!(
            pool.job_info(old_id).is_none(),
            "oldest finished job {old_id} should have been pruned"
        );
    }
    for &recent_id in &fast_ids[4..7] {
        let info = pool
            .job_info(recent_id)
            .expect("recent finished job retained");
        assert!(info.completed && info.succeeded);
    }

    // Explicit partial prune keeps the single most recent finished job + active job.
    assert_eq!(pool.prune_finished_to(1), 2);
    assert_eq!(pool.finished_count(), 1);
    assert_eq!(pool.active_count(), 1);
    assert!(pool.job_info(fast_ids[6]).is_some());
    assert!(pool.job_info(fast_ids[5]).is_none());

    // Explicit full prune clears all finished jobs while keeping active job.
    assert_eq!(pool.prune_finished(), 1);
    assert_eq!(pool.finished_count(), 0);
    assert_eq!(pool.active_count(), 1);
    assert_eq!(pool.total_count(), 1);

    // Setting max_finished_jobs(0) prunes the active job automatically as soon as it finishes.
    pool.set_max_finished_jobs(0);
    active_release_tx.send(()).unwrap();
    wait_until("active job finishes and auto-prunes", || {
        pool.total_count() == 0
    });
    assert_eq!(pool.active_count(), 0);
    assert_eq!(pool.finished_count(), 0);
    assert_eq!(pool.running_count(), 0);
}

#[test]
fn take_job_outlives_pool_drop_while_non_taken_jobs_follow_cancel_on_drop_policy() {
    let mut pool = BackgroundComputePool::with_max_concurrent(2);

    // Slot 1: detached running job that must survive pool drop without cancellation.
    let (taken_running_started_tx, taken_running_started_rx) = mpsc::channel();
    let (release_taken_tx, release_taken_rx) = mpsc::channel();
    let taken_running_id = pool
        .spawn_job("taken-running", move |ctx| {
            taken_running_started_tx.send(()).unwrap();
            release_taken_rx.recv().unwrap();
            if ctx.is_cancelled() {
                return Err("unexpected cancellation on taken running job".to_string());
            }
            Ok("taken-running-survived".to_string())
        })
        .expect("spawn taken-running");

    // Slot 2: non-taken running job that must observe cancellation on pool drop.
    let (owned_running_started_tx, owned_running_started_rx) = mpsc::channel();
    let (owned_saw_cancel_tx, owned_saw_cancel_rx) = mpsc::channel();
    let _owned_running_id = pool
        .spawn_job("owned-running", move |ctx| {
            owned_running_started_tx.send(()).unwrap();
            let deadline = Instant::now() + TIMEOUT;
            while !ctx.is_cancelled() {
                if Instant::now() >= deadline {
                    return Err("never saw cancel".to_string());
                }
                thread::sleep(Duration::from_millis(2));
            }
            let _ = owned_saw_cancel_tx.send(());
            Err("cancelled".to_string())
        })
        .expect("spawn owned-running");

    taken_running_started_rx
        .recv_timeout(TIMEOUT)
        .expect("taken-running started");
    owned_running_started_rx
        .recv_timeout(TIMEOUT)
        .expect("owned-running started");

    // Queued 1: non-taken queued job that must be cancelled on drop and never execute.
    let owned_queued_ran = Arc::new(AtomicBool::new(false));
    let owned_queued_ran_ref = Arc::clone(&owned_queued_ran);
    let (owned_queued_dropped_tx, owned_queued_dropped_rx) = mpsc::channel();
    let drop_sentinel = DropSignal(Some(owned_queued_dropped_tx));
    let _owned_queued_id = pool
        .spawn_job("owned-queued", move |_ctx| {
            let _keep = drop_sentinel;
            owned_queued_ran_ref.store(true, Ordering::SeqCst);
            Ok("should never run".to_string())
        })
        .expect("spawn owned-queued");

    // Queued 2: detached queued job that must NOT be cancelled on drop and must run to completion.
    let taken_queued_id = pool
        .spawn_job("taken-queued", |ctx| {
            if ctx.is_cancelled() {
                return Err("unexpected cancellation on taken queued job".to_string());
            }
            Ok("taken-queued-survived".to_string())
        })
        .expect("spawn taken-queued");

    // Detach both taken jobs before dropping the pool.
    let taken_running_handle = pool
        .take_job(taken_running_id)
        .expect("take running handle");
    let taken_queued_handle = pool.take_job(taken_queued_id).expect("take queued handle");

    assert_eq!(pool.queued_count(), 2);

    // Dropping the pool must not block on taken_running, must cancel & drop owned_queued,
    // and must signal cancellation to owned_running.
    drop(pool);

    owned_queued_dropped_rx
        .recv_timeout(TIMEOUT)
        .expect("owned-queued closure dropped on pool drop");
    assert!(
        !owned_queued_ran.load(Ordering::SeqCst),
        "non-taken queued job must never execute after pool drop"
    );

    owned_saw_cancel_rx
        .recv_timeout(TIMEOUT)
        .expect("non-taken running job must observe cancel on pool drop");

    // Once owned_running exits its slot, the detached queued job runs and completes cleanly.
    let taken_queued_info = taken_queued_handle.wait();
    assert!(
        taken_queued_info.completed && taken_queued_info.succeeded,
        "{taken_queued_info:?}"
    );
    assert_eq!(taken_queued_info.summary, "taken-queued-survived");

    // Release the detached running job after pool drop and confirm it finishes cleanly.
    release_taken_tx.send(()).unwrap();
    let taken_running_info = taken_running_handle.wait();
    assert!(
        taken_running_info.completed && taken_running_info.succeeded,
        "{taken_running_info:?}"
    );
    assert_eq!(taken_running_info.summary, "taken-running-survived");
}

#[test]
fn request_cancel_on_queued_job_cancels_immediately_without_running() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let _blocker = pool
        .spawn_job("blocker", move |_ctx| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok("done".to_string())
        })
        .expect("spawn blocker");
    started_rx.recv_timeout(TIMEOUT).expect("blocker started");

    // Cancel a pool-owned queued job via pool.request_cancel.
    let pool_queued_ran = Arc::new(AtomicBool::new(false));
    let pool_queued_ran_ref = Arc::clone(&pool_queued_ran);
    let pool_queued_id = pool
        .spawn_job("pool-queued", move |_ctx| {
            pool_queued_ran_ref.store(true, Ordering::SeqCst);
            Ok("should not run".to_string())
        })
        .expect("spawn pool-queued");

    assert!(pool.request_cancel(pool_queued_id));
    let info = pool
        .job_info(pool_queued_id)
        .expect("cancelled queued job info");
    assert!(info.completed && !info.succeeded, "{info:?}");
    assert!(info.summary.contains("cancelled"), "{}", info.summary);
    assert!(!pool_queued_ran.load(Ordering::SeqCst));

    // Cancel a taken queued job via BackgroundJobHandle::request_cancel while blocker is still held.
    let taken_queued_ran = Arc::new(AtomicBool::new(false));
    let taken_queued_ran_ref = Arc::clone(&taken_queued_ran);
    let taken_queued_id = pool
        .spawn_job("taken-queued", move |_ctx| {
            taken_queued_ran_ref.store(true, Ordering::SeqCst);
            Ok("should not run".to_string())
        })
        .expect("spawn taken-queued");
    let handle = pool.take_job(taken_queued_id).expect("take queued job");
    handle.request_cancel();
    let taken_info = handle.wait();
    assert!(
        taken_info.completed && !taken_info.succeeded,
        "{taken_info:?}"
    );
    assert!(
        taken_info.summary.contains("cancelled"),
        "{}",
        taken_info.summary
    );
    assert!(!taken_queued_ran.load(Ordering::SeqCst));

    release_tx.send(()).unwrap();
    let remaining = pool.join_all();
    assert!(remaining.iter().any(|r| r.succeeded));
}
