//! Tasks that wait for other tasks.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use rayon::Scope;

use crate::Pool;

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

#[derive(Default)]
pub struct TaskGraph {
    tasks: Vec<TaskFn>,
    /// How many each one waits for.
    waits: Vec<usize>,
    /// Those that wait for each one.
    after: Vec<Vec<usize>>,
}

/// A task while the graph runs.
struct Running {
    task: Mutex<Option<TaskFn>>,
    waits: AtomicUsize,
    /// Something that it needs has failed.
    lost: AtomicBool,
    after: Vec<usize>,
    outcome: OnceLock<TaskOutcome>,
}

impl TaskGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_task(&mut self, f: impl FnOnce() -> Result<(), ()> + Send + 'static) -> TaskId {
        self.tasks.push(Box::new(f));
        self.waits.push(0);
        self.after.push(Vec::new());
        TaskId(self.tasks.len() - 1)
    }

    /// Declare that `task` depends on `prerequisite`.
    pub fn add_dependency(
        &mut self,
        prerequisite: TaskId,
        task: TaskId,
    ) -> Result<(), GraphBuildError> {
        let (TaskId(first), TaskId(then)) = (prerequisite, task);
        let count = self.tasks.len();
        if first >= count || then >= count || first == then {
            return Err(GraphBuildError::InvalidDependency);
        }
        if self.after[first].contains(&then) {
            return Ok(());
        }
        if self.leads_to(then, first) {
            return Err(GraphBuildError::CycleDetected);
        }
        self.after[first].push(then);
        self.waits[then] += 1;
        Ok(())
    }

    fn leads_to(&self, from: usize, to: usize) -> bool {
        let mut seen = vec![false; self.tasks.len()];
        let mut todo = VecDeque::from([from]);
        while let Some(at) = todo.pop_front() {
            if at == to {
                return true;
            }
            if !std::mem::replace(&mut seen[at], true) {
                todo.extend(&self.after[at]);
            }
        }
        false
    }

    /// Does all tasks on the pool, each after those that it depends on. One that depends on a task
    /// which fails or is skipped is skipped.
    pub fn run(self, pool: &Pool) -> Vec<TaskOutcome> {
        let parts = self.tasks.into_iter().zip(self.waits).zip(self.after);
        let all: Vec<Running> = parts
            .map(|((task, waits), after)| Running {
                task: Mutex::new(Some(task)),
                waits: AtomicUsize::new(waits),
                lost: AtomicBool::new(false),
                after,
                outcome: OnceLock::new(),
            })
            .collect();
        let first: Vec<usize> = (0..all.len())
            .filter(|&at| all[at].waits.load(Ordering::Relaxed) == 0)
            .collect();
        pool.run(|| {
            rayon::scope(|scope| {
                for at in first {
                    let all = &all;
                    scope.spawn(move |scope| run(all, at, scope));
                }
            });
        });
        let outcome = |one: Running| one.outcome.into_inner().unwrap_or(TaskOutcome::Skipped);
        all.into_iter().map(outcome).collect()
    }
}

fn run<'s>(all: &'s [Running], at: usize, scope: &Scope<'s>) {
    let one = &all[at];
    let task = (one.task.lock().unwrap_or_else(PoisonError::into_inner)).take();
    let outcome = match task {
        _ if one.lost.load(Ordering::Acquire) => TaskOutcome::Skipped,
        Some(task) => match catch_unwind(AssertUnwindSafe(task)) {
            Ok(Ok(())) => TaskOutcome::Succeeded,
            Ok(Err(())) | Err(_) => TaskOutcome::Failed,
        },
        None => TaskOutcome::Failed,
    };
    let _ = one.outcome.set(outcome);
    for &then in &one.after {
        let next = &all[then];
        if outcome != TaskOutcome::Succeeded {
            next.lost.store(true, Ordering::Release);
        }
        // The last one that it waits for lets it begin.
        if next.waits.fetch_sub(1, Ordering::AcqRel) == 1 {
            scope.spawn(move |scope| run(all, then, scope));
        }
    }
}
