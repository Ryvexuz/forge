//! Threads for work that must not hold up the game: reading and decoding files, building colliders.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    idle: usize,
    threads: Vec<JoinHandle<()>>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        // Jobs run without the lock, so nothing leaves the queue half changed.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut queue = self.queue();
        loop {
            if let Some(job) = queue.jobs.pop_front() {
                drop(queue);
                // Whoever waits for the result finds out that there is none.
                let _ = catch_unwind(AssertUnwindSafe(job));
                queue = self.queue();
            } else if queue.closed {
                return;
            } else {
                queue.idle += 1;
                queue = (self.wake.wait(queue)).unwrap_or_else(PoisonError::into_inner);
                queue.idle -= 1;
            }
        }
    }
}

/// Does jobs in the order they come. Threads begin when there is something to do.
pub struct Crew {
    shared: Arc<Shared>,
    most: usize,
}

impl std::fmt::Debug for Crew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Crew({})", self.most)
    }
}

impl Default for Crew {
    /// A third of the processor. The game, the picture and the sound need the rest.
    fn default() -> Self {
        let all = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            shared: Arc::default(),
            most: (all / 3).clamp(1, 4),
        }
    }
}

impl Crew {
    /// For `most` jobs at the same time.
    pub fn new(most: usize) -> Self {
        Self {
            shared: Arc::default(),
            most: most.max(1),
        }
    }

    /// How many jobs are done at the same time.
    pub fn size(&self) -> usize {
        self.most
    }

    pub fn run<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Task<T> {
        let (out, result) = channel();
        let mut queue = self.shared.queue();
        queue.jobs.push_back(Box::new(move || {
            // Nobody may want it any more.
            let _ = out.send(work());
        }));
        if queue.idle < queue.jobs.len() && queue.threads.len() < self.most {
            let shared = self.shared.clone();
            let thread = std::thread::Builder::new().name("game crew".to_owned());
            match thread.spawn(move || shared.work()) {
                Ok(thread) => queue.threads.push(thread),
                Err(_) if !queue.threads.is_empty() => {}
                Err(_) => {
                    // Without any thread it has to be done here.
                    let job = queue.jobs.pop_back();
                    drop(queue);
                    let _ = job.map(|job| catch_unwind(AssertUnwindSafe(job)));
                    return Task(result);
                }
            }
        }
        drop(queue);
        self.shared.wake.notify_one();
        Task(result)
    }
}

impl Drop for Crew {
    fn drop(&mut self) {
        let mut queue = self.shared.queue();
        queue.closed = true;
        queue.jobs.clear();
        let threads = std::mem::take(&mut queue.threads);
        drop(queue);
        self.shared.wake.notify_all();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

/// Something that a [`Crew`] was asked for.
#[derive(Debug)]
pub struct Task<T>(Receiver<T>);

const BROKEN: &str = "it stopped with an error of the engine";

impl<T> Task<T> {
    /// The result, once, as soon as it is there.
    pub fn poll(&self) -> Option<Result<T, String>> {
        match self.0.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(BROKEN.to_owned())),
        }
    }

    pub fn wait(self) -> Result<T, String> {
        self.0.recv().map_err(|_| BROKEN.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_are_done_and_a_broken_one_harms_no_other() {
        let crew = Crew::default();
        let tasks: Vec<_> = (0..50).map(|n| crew.run(move || n * 2)).collect();
        let broken = crew.run(|| -> u32 { std::panic::resume_unwind(Box::new(())) });
        let sum: u32 = tasks.into_iter().map(|task| task.wait().unwrap()).sum();
        assert_eq!(sum, 2450);
        assert!(broken.wait().is_err());
        let later = crew.run(|| 1);
        let mut result = later.poll();
        while result.is_none() {
            std::thread::yield_now();
            result = later.poll();
        }
        assert_eq!(result, Some(Ok(1)));
        assert!(crew.shared.queue().threads.len() <= crew.size());
    }
}
