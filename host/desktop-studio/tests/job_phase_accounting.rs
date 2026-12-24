//! Actual worker and bridge lifecycle checks. Channel barriers hold each transition
//! open while the owner inspects history or attempts publication.
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use asset_db::{AssetDb, AssetDbError, AssetId, AssetKind, ProvenanceRecord, sha256_hex};
use background_jobs::{
    BackgroundComputePool, BackgroundJobOutcome as Outcome, BackgroundJobPhase as Worker,
};
use desktop_studio::background_jobs;

#[path = "../src/asset_merge.rs"]
mod asset_merge;
#[path = "../src/bridge_jobs.rs"]
mod bridge_jobs;
mod scratch;

use bridge_jobs::{BridgeJob, BridgeJobError, BridgeJobPhase as Bridge};

const TIMEOUT: Duration = Duration::from_secs(10);

fn wait(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < end, "worker did not reach expected phase");
        std::thread::yield_now();
    }
}

#[test]
fn a_cloned_worker_context_cannot_rewrite_terminal_history() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (tx, rx) = mpsc::channel();
    let id = pool
        .spawn_job("save", move |ctx| {
            tx.send(ctx.clone()).unwrap();
            Ok("committed".into())
        })
        .unwrap();
    let context = rx.recv_timeout(TIMEOUT).unwrap();
    wait(|| pool.job_info(id).unwrap().completed);
    context.set_progress(0.25, "stale progress");
    let info = pool.job_info(id).unwrap();
    assert!(info.completed && info.succeeded);
    assert_eq!(info.progress, 1.0);
    assert_eq!(info.summary, "committed");
    assert_eq!(pool.finished_count(), 1);
    assert_eq!(pool.prune_finished(), 1);
}

#[test]
fn pool_cancellation_accepted_during_the_ready_hook_blocks_publication() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (run, start) = mpsc::channel();
    let (ready, seen) = mpsc::channel();
    let (resume, hold) = mpsc::channel();
    let mut job = BridgeJob::spawn(&mut pool, "mesh", move |db| {
        start.recv_timeout(TIMEOUT).unwrap();
        db.upsert("mesh", AssetKind::Mesh, vec![1], BTreeMap::new());
        Ok::<_, String>(())
    })
    .unwrap();
    job.on_finished(move || {
        ready.send(()).unwrap();
        let _ = hold.recv_timeout(TIMEOUT);
    });
    let token = job.cancel_token();
    let observer = job.observer();
    run.send(()).unwrap();
    seen.recv_timeout(TIMEOUT).unwrap();
    assert!(job.is_finished());
    assert_eq!(observer.phase(), Bridge::Ready);
    assert_eq!(observer.worker().phase(), Worker::Running);
    assert!(pool.request_cancel(job.job_id()));
    assert!(observer.cancellation_requested());
    assert_eq!(observer.phase(), Bridge::Cancelled);
    resume.send(()).unwrap();
    assert_eq!(pool.join_all().len(), 1);
    let mut db = AssetDb::new();
    let subscriber = db.subscribe("owner", None);
    assert_eq!(
        job.poll_commit(&mut db),
        Some(Err(BridgeJobError::Cancelled))
    );
    assert!(job.is_cancelled() && token.is_cancelled());
    assert_eq!(db.asset_count(), 0);
    assert!(db.drain_events(subscriber).is_empty());
    assert_eq!(
        job.poll_commit(&mut db),
        Some(Err(BridgeJobError::AlreadyConsumed))
    );
}

#[test]
fn late_cancel_token_cannot_relabel_a_consumed_merge() {
    let mut pool = BackgroundComputePool::new();
    let mut job = BridgeJob::spawn(&mut pool, "asset", |worker| {
        Ok::<_, String>(worker.upsert("mesh", AssetKind::Mesh, vec![2], BTreeMap::new()))
    })
    .unwrap();
    let token = job.cancel_token();
    let observer = job.observer();
    let mut db = AssetDb::new();
    let commit = job
        .wait_and_commit_timeout(&mut db, TIMEOUT)
        .unwrap()
        .unwrap();
    token.cancel();
    assert!(job.is_consumed() && job.is_finished());
    assert!(!job.is_cancelled());
    assert!(!token.is_cancelled());
    assert_eq!(observer.phase(), Bridge::Merged);
    assert!(!observer.cancellation_requested());
    let id = commit.remap_id(commit.output).unwrap();
    assert_eq!(db.get(id).unwrap().payload.as_slice(), &[2]);
    assert_eq!(
        job.poll_commit(&mut db),
        Some(Err(BridgeJobError::AlreadyConsumed))
    );
}

#[test]
fn queued_cancel_and_worker_panic_signal_one_readiness_each() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (release, hold) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let mut panic_job = BridgeJob::<(), String>::spawn(&mut pool, "panic", move |worker| {
        hold.recv_timeout(TIMEOUT).unwrap();
        worker.upsert("discard", AssetKind::Mesh, vec![0], BTreeMap::new());
        panic!("worker failure")
    })
    .unwrap();
    let ready = tx.clone();
    panic_job.on_finished(move || ready.send("panic").unwrap());
    let mut queued =
        BridgeJob::<(), String>::spawn(&mut pool, "queued", |_| panic!("cancelled worker started"))
            .unwrap();
    queued.on_finished(move || tx.send("cancelled").unwrap());
    let cancelled = queued.observer();
    let panicked = panic_job.observer();
    assert_eq!(cancelled.phase(), Bridge::Pending);
    assert_eq!(cancelled.worker().phase(), Worker::Queued);
    assert!(queued.cancel_in_pool(&pool));
    assert!(!queued.cancel_in_pool(&pool));
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), "cancelled");
    assert_eq!(cancelled.phase(), Bridge::Cancelled);
    assert_eq!(
        cancelled.worker().phase(),
        Worker::Finished(Outcome::Cancelled)
    );
    release.send(()).unwrap();
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), "panic");
    assert_eq!(panicked.phase(), Bridge::Panicked);
    assert_eq!(pool.join_all().len(), 2);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    let mut db = AssetDb::new();
    assert_eq!(
        queued.poll_commit(&mut db),
        Some(Err(BridgeJobError::Cancelled))
    );
    assert_eq!(
        panic_job.poll_commit(&mut db),
        Some(Err(BridgeJobError::Panicked("worker failure".into())))
    );
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn observers_survive_saturation_pruning_and_zero_retention_without_changing_counts() {
    let mut pool = BackgroundComputePool::with_limits(1, 1);
    let (started, running) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let first = pool
        .spawn_observed_job("first", move |ctx| {
            // A progress label is not a phase.
            ctx.set_progress(0.6, "queued");
            started.send(()).unwrap();
            hold.recv_timeout(TIMEOUT).unwrap();
            assert!(ctx.is_cancelled());
            Ok("finished despite cancellation".into())
        })
        .unwrap();
    running.recv_timeout(TIMEOUT).unwrap();
    let pending = Arc::new(vec![3; 1024]);
    let payload = Arc::downgrade(&pending);
    let second = pool
        .spawn_observed_job("second", move |_| {
            drop(pending);
            panic!("a withdrawn job ran")
        })
        .unwrap();
    let third = pool
        .spawn_observed_job("third", |_| panic!("worker panic"))
        .unwrap();
    let fourth = pool
        .spawn_observed_job("fourth", |_| Err("cancelled".into()))
        .unwrap();
    assert_eq!(first.phase(), Worker::Running);
    assert_eq!(
        pool.observe(first.job_id()).unwrap().info().summary,
        "queued"
    );
    assert_eq!(second.phase(), Worker::Queued);
    assert_eq!(
        (
            pool.active_count(),
            pool.running_count(),
            pool.queued_count()
        ),
        (4, 1, 3)
    );
    assert!(pool.request_cancel(second.job_id()));
    assert!(!pool.request_cancel(second.job_id()));
    assert_eq!(second.phase(), Worker::Finished(Outcome::Cancelled));
    assert!(second.cancellation_requested() && payload.upgrade().is_none());
    assert_eq!(
        (
            pool.active_count(),
            pool.running_count(),
            pool.queued_count()
        ),
        (3, 1, 2)
    );
    assert_eq!(pool.prune_finished(), 1);
    assert!(pool.observe(second.job_id()).is_none());
    assert!(pool.request_cancel(first.job_id()));
    assert!(first.cancellation_requested());
    assert_eq!(first.phase(), Worker::Running);
    pool.set_max_finished_jobs(0);
    release.send(()).unwrap();
    wait(|| pool.total_count() == 0);
    assert_eq!(first.phase(), Worker::Finished(Outcome::Succeeded));
    assert!(first.info().succeeded && first.cancellation_requested());
    assert_eq!(third.phase(), Worker::Finished(Outcome::Panicked));
    assert!(third.info().summary.contains("worker panic"));
    assert_eq!(fourth.phase(), Worker::Finished(Outcome::Failed));
    assert!(!fourth.cancellation_requested());
    assert_eq!(
        (
            pool.active_count(),
            pool.running_count(),
            pool.queued_count(),
            pool.finished_count()
        ),
        (0, 0, 0, 0)
    );
    let instant = pool
        .spawn_observed_job("fast", |_| Ok("ok".into()))
        .unwrap();
    wait(|| instant.phase() == Worker::Finished(Outcome::Succeeded));
    assert!(pool.observe(instant.job_id()).is_none());
    assert!(pool.join_all().is_empty());
}

#[test]
fn pool_drop_cancels_owned_work_and_a_taken_queued_handle_still_runs() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (release, hold) = mpsc::channel();
    let (started, running) = mpsc::channel();
    let owned = BridgeJob::spawn_with_context(&mut pool, "running", move |ctx, db| {
        started.send(()).unwrap();
        hold.recv_timeout(TIMEOUT).unwrap();
        assert!(ctx.is_cancelled());
        db.upsert("discard", AssetKind::Generic, vec![7], BTreeMap::new());
        Ok::<_, String>(())
    })
    .unwrap();
    running.recv_timeout(TIMEOUT).unwrap();
    let status = owned.observer();
    let queued = pool
        .spawn_observed_job("queued", |_| panic!("queued worker started"))
        .unwrap();
    let detached = pool
        .spawn_job("detached", |ctx| {
            assert!(!ctx.is_cancelled());
            Ok("survived".into())
        })
        .unwrap();
    let handle = pool.take_job(detached).unwrap();
    let observer = handle.observer();
    assert_eq!(pool.total_count(), 2);
    assert_eq!(pool.queued_count(), 2);
    assert_eq!(observer.phase(), Worker::Queued);
    drop(pool);
    assert_eq!(queued.phase(), Worker::Finished(Outcome::Cancelled));
    assert_eq!(status.worker().phase(), Worker::Running);
    assert_eq!(status.phase(), Bridge::Pending);
    assert!(status.cancellation_requested());
    assert!(!observer.cancellation_requested());
    release.send(()).unwrap();
    let mut target = AssetDb::new();
    assert_eq!(
        owned.wait_and_commit(&mut target),
        Err(BridgeJobError::Cancelled)
    );
    assert_eq!(target.asset_count(), 0);
    assert_eq!(status.phase(), Bridge::Cancelled);
    wait(|| handle.is_finished());
    assert_eq!(handle.wait().summary, "survived");
    assert_eq!(observer.phase(), Worker::Finished(Outcome::Succeeded));
}

#[test]
fn a_ready_derived_result_can_be_cancelled_after_history_pruning_with_no_retained_bytes() {
    let mut pool = BackgroundComputePool::with_limits(1, 0);
    let mut base = AssetDb::new();
    let id = base.upsert("input", AssetKind::Generic, vec![1], BTreeMap::new());
    let snapshot = Arc::downgrade(&base.get(id).unwrap().payload);
    let (tx, rx) = mpsc::channel();
    let job = BridgeJob::spawn_derived(&mut pool, "ready", &base, move |_, dispatch, worker| {
        assert_eq!(dispatch.get(id).unwrap().payload.as_slice(), &[1]);
        let out = worker.upsert("staged", AssetKind::Mesh, vec![2], BTreeMap::new());
        let output = Arc::new(vec![3]);
        tx.send((
            Arc::downgrade(&worker.get(out).unwrap().payload),
            Arc::downgrade(&output),
        ))
        .unwrap();
        Ok::<_, String>((output, vec![out]))
    })
    .unwrap();
    drop(base);
    let token = job.cancel_token();
    let status = job.observer();
    let (staged, output) = rx.recv_timeout(TIMEOUT).unwrap();
    wait(|| status.worker().phase() == Worker::Finished(Outcome::Succeeded));
    assert_eq!(status.phase(), Bridge::Ready);
    assert!(pool.observe(job.job_id()).is_none());
    assert!(
        snapshot.upgrade().is_some() && staged.upgrade().is_some() && output.upgrade().is_some()
    );
    token.cancel();
    assert!(
        snapshot.upgrade().is_none() && staged.upgrade().is_none() && output.upgrade().is_none()
    );
    assert_eq!(status.phase(), Bridge::Cancelled);
    assert_eq!(
        status.worker().phase(),
        Worker::Finished(Outcome::Succeeded)
    );
    assert!(status.cancellation_requested());
    let mut target = AssetDb::new();
    assert_eq!(
        job.wait_and_commit(&mut target),
        Err(BridgeJobError::Cancelled)
    );
    assert_eq!(target.asset_count(), 0);
    token.cancel();
    assert_eq!(status.phase(), Bridge::Cancelled);
}

#[test]
fn readiness_is_distinct_from_merging_and_host_work() {
    let mut pool = BackgroundComputePool::new();
    let dir = scratch::create_dir(std::env::temp_dir(), "bridge-publication");
    let path = dir.join("output");
    let destination = path.clone();
    let job = BridgeJob::spawn(&mut pool, "file action", move |_| {
        Ok::<_, String>(move || std::fs::File::create_new(destination))
    })
    .unwrap();
    let status = job.observer();
    wait(|| job.is_finished());
    assert_eq!(status.phase(), Bridge::Ready);
    std::fs::write(&path, b"incumbent").unwrap();
    let mut candidate = AssetDb::new();
    let done = job.wait_and_commit(&mut candidate).unwrap();
    assert_eq!(status.phase(), Bridge::Merged);
    assert_eq!(
        (done.output)().unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"incumbent");
    assert_eq!(status.phase(), Bridge::Merged);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

fn provenance(parent: &[u8]) -> ProvenanceRecord {
    ProvenanceRecord {
        creator_tool: "worker".into(),
        creator_version: "1".into(),
        parent_hashes: vec![sha256_hex(parent)],
        params: BTreeMap::new(),
        transform_id: "convert".into(),
        timestamp_unix_ms: 13,
    }
}

fn derived(
    pool: &mut BackgroundComputePool,
    target: &AssetDb,
    parent: &'static str,
    declare: bool,
) -> BridgeJob<AssetId, String> {
    BridgeJob::spawn_derived(pool, "derive", target, move |ctx, snapshot, worker| {
        assert_eq!(worker.asset_count(), 0);
        let source = snapshot.get_by_uri(parent).unwrap();
        let local = worker.upsert(
            parent,
            source.kind,
            source.payload.to_vec(),
            source.metadata.clone(),
        );
        let output = worker.upsert("result", AssetKind::Texture, vec![9], BTreeMap::new());
        worker.add_dependency(output, local).unwrap();
        if declare {
            worker
                .set_provenance(output, provenance(&source.payload))
                .unwrap();
        }
        worker.upsert("scratch", AssetKind::Generic, vec![0], BTreeMap::new());
        ctx.set_progress(0.8, "built");
        Ok((output, vec![output]))
    })
    .unwrap()
}

#[test]
fn selected_derived_outputs_replace_edges_and_provenance_but_generic_merges_stay_additive() {
    let mut pool = BackgroundComputePool::new();
    let mut db = AssetDb::new();
    let a = db.upsert("a", AssetKind::Generic, vec![1], BTreeMap::new());
    let b = db.upsert("b", AssetKind::Generic, vec![2], BTreeMap::new());
    let first = derived(&mut pool, &db, "a", true)
        .wait_and_commit(&mut db)
        .unwrap();
    let id = first.remap_id(first.output).unwrap();
    assert_eq!(first.id_map.len(), 2);
    assert_eq!(db.dependencies(id), [a]);
    assert_eq!(db.provenance(id), Some(&provenance(&[1])));
    let job = derived(&mut pool, &db, "b", false);
    let status = job.observer();
    let unrelated = db.upsert("other", AssetKind::Generic, vec![5], BTreeMap::new());
    let subscriber = db.subscribe("changes", None);
    let result = job.wait_and_commit(&mut db).unwrap();
    assert_eq!(status.phase(), Bridge::Merged);
    assert_eq!(result.remap_id(result.output), Some(id));
    assert_eq!(db.dependencies(id), [b]);
    assert!(db.dependents(a).is_empty());
    assert_eq!(db.dependents(b), [id]);
    assert!(db.provenance(id).is_none());
    assert_eq!(db.get(id).unwrap().version, 2);
    assert_eq!(db.get(unrelated).unwrap().payload.as_slice(), &[5]);
    assert!(db.get_by_uri("scratch").is_none());
    let events = db.drain_events(subscriber);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, id);
    derived(&mut pool, &db, "b", false)
        .wait_and_commit(&mut db)
        .unwrap();
    assert_eq!(db.get(id).unwrap().version, 2);
    assert!(db.drain_events(subscriber).is_empty());
    let generic = BridgeJob::spawn(&mut pool, "add", |db| {
        let a = db.upsert("a", AssetKind::Generic, vec![1], BTreeMap::new());
        let out = db.upsert("result", AssetKind::Texture, vec![4], BTreeMap::new());
        db.add_dependency(out, a).unwrap();
        Ok::<_, String>(())
    })
    .unwrap();
    generic.wait_and_commit(&mut db).unwrap();
    assert_eq!(db.dependencies(id), [a, b]);
    assert_eq!(db.get(id).unwrap().payload.as_slice(), &[4]);
}

#[test]
fn changed_inputs_or_prior_ancestry_reject_the_whole_derived_publication() {
    let mut pool = BackgroundComputePool::new();
    let mut db = AssetDb::new();
    let input = db.upsert("a", AssetKind::Generic, vec![1], BTreeMap::new());
    let other = db.upsert("b", AssetKind::Generic, vec![2], BTreeMap::new());
    let previous = db.upsert("result", AssetKind::Texture, vec![8], BTreeMap::new());
    for changed in [input, previous] {
        let mut job = derived(&mut pool, &db, "a", true);
        let status = job.observer();
        wait(|| status.phase() == Bridge::Ready);
        if changed == input {
            db.upsert("a", AssetKind::Generic, vec![7], BTreeMap::new());
        } else {
            db.add_dependency(previous, other).unwrap();
        }
        let before = db.get(previous).unwrap().clone();
        let prior_edges = db.dependencies(previous);
        let events = db.subscribe("events", None);
        assert_eq!(
            job.wait_and_commit_timeout(&mut db, TIMEOUT),
            Some(Err(BridgeJobError::Merge(AssetDbError::RevisionMismatch(
                changed
            ))))
        );
        assert_eq!(status.phase(), Bridge::MergeFailed);
        assert_eq!(
            job.poll_commit(&mut db),
            Some(Err(BridgeJobError::AlreadyConsumed))
        );
        assert_eq!(db.get(previous), Some(&before));
        assert_eq!(db.dependencies(previous), prior_edges);
        assert!(db.provenance(previous).is_none() && db.get_by_uri("scratch").is_none());
        assert!(db.drain_events(events).is_empty());
    }
}

#[test]
fn failed_worker_reports_once_and_a_late_cancel_does_not_hide_the_io_error() {
    let mut pool = BackgroundComputePool::new();
    let dir = scratch::create_dir(std::env::temp_dir(), "bridge-input");
    let path = dir.join("missing");
    let mut job = BridgeJob::spawn(&mut pool, "missing source", move |worker| {
        worker.upsert("partial", AssetKind::Generic, vec![1], BTreeMap::new());
        std::fs::read(path)
    })
    .unwrap();
    let token = job.cancel_token();
    let status = job.observer();
    wait(|| status.worker().phase() == Worker::Finished(Outcome::Failed));
    token.cancel();
    assert_eq!(status.phase(), Bridge::Failed);
    let mut db = AssetDb::new();
    assert!(
        matches!(job.poll_commit(&mut db),Some(Err(BridgeJobError::Bridge(e))) if e.kind()==std::io::ErrorKind::NotFound)
    );
    assert!(matches!(
        job.poll_commit(&mut db),
        Some(Err(BridgeJobError::AlreadyConsumed))
    ));
    assert_eq!(db.asset_count(), 0);
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn dropping_a_ready_bridge_releases_payloads_but_observers_keep_the_outcome() {
    let mut pool = BackgroundComputePool::new();
    let result = Arc::new(vec![1]);
    let output = Arc::downgrade(&result);
    let job = BridgeJob::spawn(&mut pool, "drop", move |_| Ok::<_, String>(result)).unwrap();
    let token = job.cancel_token();
    let status = job.observer();
    wait(|| status.phase() == Bridge::Ready);
    assert!(output.upgrade().is_some());
    drop(job);
    assert!(output.upgrade().is_none());
    assert!(token.is_cancelled() && status.cancellation_requested());
    assert_eq!(status.phase(), Bridge::Cancelled);
    assert_eq!(pool.join_all().len(), 1);
    assert_eq!(status.phase(), Bridge::Cancelled);
}

#[test]
fn empty_derived_selection_has_no_additive_fallback() {
    let mut pool = BackgroundComputePool::new();
    let mut db = AssetDb::new();
    let job = BridgeJob::spawn_derived(&mut pool, "private", &db, |_, _, worker| {
        let scratch = worker.upsert("scratch", AssetKind::Generic, vec![1], BTreeMap::new());
        Ok::<_, String>((scratch, vec![]))
    })
    .unwrap();
    let status = job.observer();
    let result = job.wait_and_commit(&mut db).unwrap();
    assert!(result.id_map.is_empty());
    assert_eq!(db.asset_count(), 0);
    assert_eq!(status.phase(), Bridge::Merged);
}

#[test]
fn unwinding_finish_hook_cannot_merge_a_pending_result_or_reopen_a_consumed_one() {
    for claim_first in [false, true] {
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let mut target = AssetDb::new();
        let (start, run) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        let mut job = BridgeJob::spawn(&mut pool, "hook", move |worker| {
            run.recv_timeout(TIMEOUT).unwrap();
            worker.upsert("mesh", AssetKind::Mesh, vec![9], BTreeMap::new());
            Ok::<_, String>(())
        })
        .unwrap();
        let observer = job.observer();
        job.on_finished(move || {
            tx.send(()).unwrap();
            hold.recv_timeout(TIMEOUT).unwrap();
            panic!("completion hook failed")
        });
        start.send(()).unwrap();
        rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(observer.phase(), Bridge::Ready);
        if claim_first {
            job.poll_commit(&mut target).unwrap().unwrap();
            assert_eq!(target.asset_count(), 1);
        }
        release.send(()).unwrap();
        assert_eq!(pool.join_all().len(), 1);
        assert_eq!(
            observer.worker().phase(),
            Worker::Finished(Outcome::Panicked)
        );
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        if claim_first {
            assert_eq!(observer.phase(), Bridge::Merged);
            assert_eq!(target.asset_count(), 1);
        } else {
            assert_eq!(observer.phase(), Bridge::Panicked);
            assert!(matches!(
                job.poll_commit(&mut target),
                Some(Err(BridgeJobError::Panicked(_)))
            ));
            assert_eq!(target.asset_count(), 0);
        }
        assert_eq!(
            job.poll_commit(&mut target),
            Some(Err(BridgeJobError::AlreadyConsumed))
        );
    }
}

#[test]
fn a_late_panic_cannot_turn_observed_cancellation_back_into_a_publishable_result_or_failure() {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (start, run) = mpsc::channel();
    let (entered, seen) = mpsc::channel();
    let (resume, hold) = mpsc::channel();
    let mut job = BridgeJob::spawn(&mut pool, "late panic", move |db| {
        run.recv_timeout(TIMEOUT).unwrap();
        db.upsert("mesh", AssetKind::Mesh, vec![7], BTreeMap::new());
        Ok::<_, String>(())
    })
    .unwrap();
    let observer = job.observer();
    let token = job.cancel_token();
    job.on_finished(move || {
        entered.send(()).unwrap();
        hold.recv_timeout(TIMEOUT).unwrap();
        panic!("cancelled completion failed")
    });
    start.send(()).unwrap();
    seen.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(observer.phase(), Bridge::Ready);
    assert!(pool.request_cancel(job.job_id()));
    assert_eq!(observer.phase(), Bridge::Cancelled);
    assert!(observer.cancellation_requested() && token.is_cancelled());
    resume.send(()).unwrap();
    assert_eq!(pool.join_all().len(), 1);
    // The worker really panicked. Publication had already been cancelled.
    assert_eq!(
        observer.worker().phase(),
        Worker::Finished(Outcome::Panicked)
    );
    assert_eq!(observer.phase(), Bridge::Cancelled);
    assert!(job.is_cancelled() && token.is_cancelled());
    let mut target = AssetDb::new();
    let subscriber = target.subscribe("owner", None);
    assert_eq!(
        job.poll_commit(&mut target),
        Some(Err(BridgeJobError::Cancelled))
    );
    assert_eq!(
        job.poll_commit(&mut target),
        Some(Err(BridgeJobError::AlreadyConsumed))
    );
    assert_eq!(target.asset_count(), 0);
    assert!(target.drain_events(subscriber).is_empty());
    assert_eq!(observer.phase(), Bridge::Cancelled);
}
