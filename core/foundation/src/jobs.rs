//! Fixed-size `ThreadPool`, `parallel_for`, deterministic `parallel_reduce`, and DAG `TaskGraph`.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

type JobFn = Box<dyn FnOnce() + Send + 'static>;

struct Queue {
    tasks: VecDeque<JobFn>,
    shutdown: bool,
}

pub struct ThreadPool {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
    num_workers: usize,
}

impl ThreadPool {
    pub fn new(num_workers: usize) -> Self {
        let count = num_workers.max(1);
        let shared = Arc::new((
            Mutex::new(Queue {
                tasks: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let s = shared.clone();
            workers.push(thread::spawn(move || loop {
                let task = {
                    let (lock, cv) = &*s;
                    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    while guard.tasks.is_empty() && !guard.shutdown {
                        guard = cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
                    }
                    if guard.shutdown && guard.tasks.is_empty() {
                        return;
                    }
                    guard.tasks.pop_front()
                };
                if let Some(f) = task {
                    let _ = catch_unwind(AssertUnwindSafe(f));
                }
            }));
        }
        Self {
            shared,
            workers,
            num_workers: count,
        }
    }

    #[inline]
    pub fn worker_count(&self) -> usize {
        self.num_workers
    }

    fn is_current_worker(&self) -> bool {
        let current = thread::current().id();
        self.workers.iter().any(|worker| worker.thread().id() == current)
    }

    fn spawn_raw<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.tasks.push_back(Box::new(f));
        cv.notify_one();
    }

    /// Execute `f(i)` for `i in 0..count` on the pool. If any item panics, returns `Err(lowest_panicked_index)`.
    pub fn parallel_for<F>(&self, count: usize, f: F) -> Result<(), usize>
    where
        F: Fn(usize) + Sync,
    {
        if count == 0 {
            return Ok(());
        }
        // All workers may be waiting on nested calls. Run our own work inline
        // and keep visiting items after a panic, just like the queued path.
        if self.is_current_worker() {
            let mut first_panic = None;
            for i in 0..count {
                if catch_unwind(AssertUnwindSafe(|| f(i))).is_err() {
                    first_panic.get_or_insert(i);
                }
            }
            return first_panic.map_or(Ok(()), Err);
        }
        let next = AtomicUsize::new(0);
        let first_panic = AtomicUsize::new(usize::MAX);
        let chunks = self.num_workers.min(count);
        let f_ref = &f;

        // SAFETY: we wait on `done_cv` until all `chunks` closures finish before returning and dropping `f_ref`, `next`, `first_panic`.
        let done = Arc::new((Mutex::new(0usize), Condvar::new()));
        let f_ptr = f_ref as *const F as usize;
        let next_ptr = &next as *const AtomicUsize as usize;
        let panic_ptr = &first_panic as *const AtomicUsize as usize;

        struct DoneGuard {
            done: Arc<(Mutex<usize>, Condvar)>,
            chunks: usize,
        }
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                let (m, cv) = &*self.done;
                let mut g = m.lock().unwrap_or_else(PoisonError::into_inner);
                *g += 1;
                if *g == self.chunks {
                    cv.notify_all();
                }
            }
        }

        for _ in 0..chunks {
            let d = done.clone();
            self.spawn_raw(move || {
                let _done_guard = DoneGuard { done: d, chunks };
                // SAFETY: `parallel_for` waits on `done` until all worker closures exit before returning, keeping `f`, `next`, and `first_panic` alive.
                let f = unsafe { &*(f_ptr as *const F) };
                // SAFETY: `next` outlives all worker closures because `parallel_for` joins via `done` before returning.
                let next = unsafe { &*(next_ptr as *const AtomicUsize) };
                // SAFETY: `first_panic` outlives all worker closures because `parallel_for` joins via `done` before returning.
                let first_panic = unsafe { &*(panic_ptr as *const AtomicUsize) };
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= count {
                        break;
                    }
                    if catch_unwind(AssertUnwindSafe(|| f(idx))).is_err() {
                        first_panic.fetch_min(idx, Ordering::Relaxed);
                    }
                }
            });
        }

        let (m, cv) = &*done;
        let mut g = m.lock().unwrap_or_else(PoisonError::into_inner);
        while *g < chunks {
            g = cv.wait(g).unwrap_or_else(PoisonError::into_inner);
        }

        let lowest = first_panic.load(Ordering::Relaxed);
        if lowest != usize::MAX {
            Err(lowest)
        } else {
            Ok(())
        }
    }

    /// Deterministic parallel map-reduce in fixed index order `0..count`.
    /// Returns `Err(lowest_panicked_index)` if any `map(i)` panics.
    pub fn parallel_reduce<T, M, R>(&self, count: usize, identity: T, map: M, reduce: R) -> Result<T, usize>
    where
        T: Clone + Send + Sync,
        M: Fn(usize) -> T + Sync,
        R: Fn(T, T) -> T,
    {
        if count == 0 {
            return Ok(identity);
        }
        let slots: Vec<Mutex<Option<T>>> = (0..count).map(|_| Mutex::new(None)).collect();
        self.parallel_for(count, |i| {
            let val = map(i);
            *slots[i].lock().unwrap_or_else(PoisonError::into_inner) = Some(val);
        })?;

        let mut acc = identity;
        for slot in slots {
            if let Some(v) = slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
                acc = reduce(acc, v);
            }
        }
        Ok(acc)
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            guard.shutdown = true;
            cv.notify_all();
        }
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphBuildError {
    InvalidDependency,
    CycleDetected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Succeeded,
    Failed,
    Skipped,
}

type TaskFn = Box<dyn FnOnce() -> Result<(), ()> + Send + 'static>;

pub struct TaskGraph {
    tasks: Vec<Option<TaskFn>>,
    deps: Vec<Vec<usize>>,
    dependents: Vec<Vec<usize>>,
}

impl Default for TaskGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskGraph {
    pub fn new() -> Self {
        Self {
            tasks: Vec::new(),
            deps: Vec::new(),
            dependents: Vec::new(),
        }
    }

    pub fn add_task<F>(&mut self, f: F) -> TaskId
    where
        F: FnOnce() -> Result<(), ()> + Send + 'static,
    {
        let id = self.tasks.len();
        self.tasks.push(Some(Box::new(f)));
        self.deps.push(Vec::new());
        self.dependents.push(Vec::new());
        TaskId(id)
    }

    /// Declare that `task` depends on `prerequisite`.
    pub fn add_dependency(&mut self, prerequisite: TaskId, task: TaskId) -> Result<(), GraphBuildError> {
        let n = self.tasks.len();
        if prerequisite.0 >= n || task.0 >= n || prerequisite.0 == task.0 {
            return Err(GraphBuildError::InvalidDependency);
        }
        if !self.deps[task.0].contains(&prerequisite.0) {
            self.deps[task.0].push(prerequisite.0);
            self.dependents[prerequisite.0].push(task.0);
        }
        if self.has_cycle() {
            // Roll back edge so graph remains acyclic.
            self.deps[task.0].pop();
            self.dependents[prerequisite.0].pop();
            return Err(GraphBuildError::CycleDetected);
        }
        Ok(())
    }

    fn has_cycle(&self) -> bool {
        let n = self.tasks.len();
        let mut in_deg: Vec<usize> = self.deps.iter().map(|d| d.len()).collect();
        let mut q = VecDeque::new();
        for (i, &deg) in in_deg.iter().enumerate() {
            if deg == 0 {
                q.push_back(i);
            }
        }
        let mut visited = 0;
        while let Some(u) = q.pop_front() {
            visited += 1;
            for &v in &self.dependents[u] {
                in_deg[v] -= 1;
                if in_deg[v] == 0 {
                    q.push_back(v);
                }
            }
        }
        visited != n
    }

    /// Execute the DAG on `pool`. Tasks whose prerequisites fail or are skipped are marked `Skipped`.
    pub fn run(mut self, pool: &ThreadPool) -> Vec<TaskOutcome> {
        let n = self.tasks.len();
        if n == 0 {
            return Vec::new();
        }
        struct GraphState {
            remaining_deps: Vec<usize>,
            poisoned: Vec<bool>,
            outcomes: Vec<Option<TaskOutcome>>,
            completed: usize,
        }
        let state = Arc::new((
            Mutex::new(GraphState {
                remaining_deps: self.deps.iter().map(|d| d.len()).collect(),
                poisoned: vec![false; n],
                outcomes: vec![None; n],
                completed: 0,
            }),
            Condvar::new(),
        ));
        let dependents = Arc::new(self.dependents);

        let initial_ready: Vec<usize> = {
            let (m, _) = &*state;
            let g = m.lock().unwrap_or_else(PoisonError::into_inner);
            (0..n).filter(|&i| g.remaining_deps[i] == 0).collect()
        };

        let task_slots: Arc<Vec<Mutex<Option<TaskFn>>>> = Arc::new(
            self.tasks.drain(..).map(Mutex::new).collect(),
        );
        let ready_q = Arc::new((Mutex::new(VecDeque::from(initial_ready)), Condvar::new()));

        // A single inline driver can drain the DAG without waiting for a free worker.
        let inline = pool.is_current_worker();
        let workers = if inline { 1 } else { pool.worker_count().min(n) };
        let (done_m, done_cv) = (Mutex::new(0usize), Condvar::new());
        let done = Arc::new((done_m, done_cv));

        // Drive tasks via pool threads pulling from `ready_q` until all `n` tasks complete.
        for _ in 0..workers {
            let rq = ready_q.clone();
            let st = state.clone();
            let deps = dependents.clone();
            let slots = task_slots.clone();
            let dn = done.clone();
            let drive = move || {
                struct GraphDoneGuard {
                    done: Arc<(Mutex<usize>, Condvar)>,
                    workers: usize,
                }
                impl Drop for GraphDoneGuard {
                    fn drop(&mut self) {
                        let (dm, dcv) = &*self.done;
                        let mut dg = dm.lock().unwrap_or_else(PoisonError::into_inner);
                        *dg += 1;
                        if *dg == self.workers {
                            dcv.notify_all();
                        }
                    }
                }
                let _done_guard = GraphDoneGuard { done: dn, workers };

                loop {
                    let next_idx = {
                        let (qm, qcv) = &*rq;
                        let mut q = qm.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if let Some(id) = q.pop_front() {
                                break Some(id);
                            }
                            let (sm, _) = &*st;
                            if sm.lock().unwrap_or_else(PoisonError::into_inner).completed == n {
                                break None;
                            }
                            q = qcv.wait(q).unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    let Some(idx) = next_idx else {
                        break;
                    };

                    let poisoned = st.0.lock().unwrap_or_else(PoisonError::into_inner).poisoned[idx];
                    let outcome = if poisoned {
                        TaskOutcome::Skipped
                    } else {
                        let f = slots[idx]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take();
                        match f {
                            Some(fun) => match catch_unwind(AssertUnwindSafe(fun)) {
                                Ok(Ok(())) => TaskOutcome::Succeeded,
                                Ok(Err(())) | Err(_) => TaskOutcome::Failed,
                            },
                            None => TaskOutcome::Failed,
                        }
                    };

                    let mut newly_ready = Vec::new();
                    {
                        let (sm, scv) = &*st;
                        let mut g = sm.lock().unwrap_or_else(PoisonError::into_inner);
                        let mut stack = vec![(idx, outcome)];
                        while let Some((cur, out)) = stack.pop() {
                            if g.outcomes[cur].is_some() {
                                continue;
                            }
                            g.outcomes[cur] = Some(out);
                            g.completed += 1;
                            for &dep in &deps[cur] {
                                if out != TaskOutcome::Succeeded {
                                    g.poisoned[dep] = true;
                                }
                                g.remaining_deps[dep] -= 1;
                                if g.remaining_deps[dep] == 0 {
                                    if g.poisoned[dep] {
                                        stack.push((dep, TaskOutcome::Skipped));
                                    } else {
                                        newly_ready.push(dep);
                                    }
                                }
                            }
                        }
                        if g.completed == n {
                            scv.notify_all();
                        }
                    }

                    {
                        let (qm, qcv) = &*rq;
                        let mut q = qm.lock().unwrap_or_else(PoisonError::into_inner);
                        for r in newly_ready {
                            q.push_back(r);
                        }
                        qcv.notify_all();
                    }
                }
            };
            if inline {
                drive();
            } else {
                pool.spawn_raw(drive);
            }
        }

        let (dm, dcv) = &*done;
        let mut dg = dm.lock().unwrap_or_else(PoisonError::into_inner);
        while *dg < workers {
            dg = dcv.wait(dg).unwrap_or_else(PoisonError::into_inner);
        }

        let st = state.0.lock().unwrap_or_else(PoisonError::into_inner);
        st.outcomes.iter().map(|o| o.unwrap_or(TaskOutcome::Skipped)).collect()
    }
}
