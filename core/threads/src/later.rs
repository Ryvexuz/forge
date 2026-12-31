use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

type Work<T> = Box<dyn FnOnce() -> T + Send>;

enum State<T> {
    Waits(Work<T>),
    Runs,
    Done(thread::Result<T>),
    /// Whoever asked has it.
    Taken,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    done: Condvar,
}

impl<T> Shared<T> {
    /// Nothing that may panic runs while it is locked.
    fn swap(
        &self,
        change: impl FnOnce(State<T>) -> (State<T>, Option<Work<T>>),
    ) -> Option<Work<T>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (next, work) = change(std::mem::replace(&mut *state, State::Taken));
        *state = next;
        work
    }

    fn begin(&self) -> Option<Work<T>> {
        self.swap(|state| match state {
            State::Waits(work) => (State::Runs, Some(work)),
            other => (other, None),
        })
    }
}

/// Something that a pool does while its owner goes on, see [`crate::Pool::later`].
pub struct Later<T>(Arc<Shared<T>>);

impl<T> std::fmt::Debug for Later<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Later")
    }
}

impl<T: Send + 'static> Later<T> {
    pub(crate) fn new(work: impl FnOnce() -> T + Send + 'static) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State::Waits(Box::new(work))),
            done: Condvar::new(),
        }))
    }

    /// What a thread of the pool has to do for it.
    pub(crate) fn job(&self) -> impl FnOnce() + Send + 'static {
        let shared = self.0.clone();
        move || {
            if let Some(work) = shared.begin() {
                let done = catch_unwind(AssertUnwindSafe(work));
                shared.swap(|_| (State::Done(done), None));
                shared.done.notify_all();
            }
        }
    }

    /// Whether [`Self::wait`] has nothing left to do or to wait for. For those that look again later
    /// instead of waiting.
    pub fn is_done(&self) -> bool {
        let state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(*state, State::Done(_))
    }

    /// The result. If nobody has begun yet, it is done here, so this never waits for a busy pool.
    pub fn wait(self) -> T {
        if let Some(work) = self.0.begin() {
            return work();
        }
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match std::mem::replace(&mut *state, State::Taken) {
                State::Done(Ok(done)) => return done,
                State::Done(Err(panic)) => {
                    drop(state);
                    resume_unwind(panic)
                }
                other => *state = other,
            }
            state = (self.0.done.wait(state)).unwrap_or_else(PoisonError::into_inner);
        }
    }
}
