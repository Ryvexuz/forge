use std::cell::{Cell, OnceCell};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use crate::Later;
use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};

/// Who does the work. Copies stand for the same threads.
#[derive(Clone)]
pub struct Pool(Kind);

#[derive(Clone)]
enum Kind {
    /// Rayon's global pool, so that libraries that use Rayon without asking land there too.
    Shared,
    Beside,
    One,
    Own(Arc<ThreadPool>),
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match &self.0 {
            Kind::Shared => "shared",
            Kind::Beside => "beside",
            Kind::One => "one",
            Kind::Own(_) => "own",
        };
        write!(f, "Pool({name}, {})", self.size())
    }
}

impl PartialEq for Pool {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Kind::Shared, Kind::Shared)
            | (Kind::Beside, Kind::Beside)
            | (Kind::One, Kind::One) => true,
            (Kind::Own(a), Kind::Own(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Default for Pool {
    fn default() -> Self {
        Self::shared()
    }
}

thread_local! {
    static BESIDE: Cell<bool> = const { Cell::new(false) };
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// All but one, which is for the thread that draws and talks to the system.
fn shared_size(frames: bool) -> usize {
    let asked = std::env::var("FORGE_THREADS").ok();
    let asked = asked.and_then(|text| text.parse().ok());
    let all = if frames {
        cores().min(num_cpus::get_physical())
    } else {
        cores()
    };
    asked.unwrap_or(all - 1).clamp(1, 256)
}

/// For programs that have to be done with a frame in time, such as games: the shared pool gets one
/// thread less than the processor has cores, instead of one less than it can run at once. Two threads
/// on one core get more done together, but each takes longer, and a step of a game is over when its
/// last piece is. Has to come first in `main`, before anything uses the pool. Says how many threads
/// there are.
pub fn for_frames() -> usize {
    begin(true)
}

fn build(name: &'static str, threads: usize) -> Option<ThreadPool> {
    let named = move |i| format!("{name} {i}");
    let builder = ThreadPoolBuilder::new().thread_name(named);
    builder.num_threads(threads).build().ok()
}

/// Makes the global pool, once, before anybody uses it. Says how many threads it has.
fn begin_shared() -> usize {
    begin(false)
}

fn begin(frames: bool) -> usize {
    static SIZE: OnceLock<usize> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let builder = ThreadPoolBuilder::new().thread_name(|i| format!("compute {i}"));
        let size = shared_size(frames);
        if builder.num_threads(size).build_global().is_ok() {
            return size;
        }
        // A library was faster. That pool serves as well, but only a thread outside of all pools
        // can ask for its size.
        std::thread::scope(|scope| {
            let asked = scope.spawn(rayon::current_num_threads).join();
            asked.unwrap_or(size)
        })
    })
}

fn beside_pool() -> Option<&'static ThreadPool> {
    static POOL: OnceLock<Option<ThreadPool>> = OnceLock::new();
    let size = (cores() / 3).clamp(1, 4);
    let make = || {
        let builder = ThreadPoolBuilder::new().thread_name(|i| format!("beside {i}"));
        // Whatever begins in it, stays in it.
        let begin = |_| BESIDE.set(true);
        let builder = builder.num_threads(size).start_handler(begin);
        builder.build().ok()
    };
    POOL.get_or_init(make).as_ref()
}

thread_local! {
    /// One for each thread that asks, so that they do not wait for each other.
    static SINGLE: OnceCell<Option<ThreadPool>> = const { OnceCell::new() };
}

fn with_single<T>(work: impl FnOnce(Option<&ThreadPool>) -> T) -> T {
    SINGLE.with(|pool| work(pool.get_or_init(|| build("single", 1)).as_ref()))
}

fn shared<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    begin_shared();
    rayon::scope(|_| work())
}

impl Pool {
    /// For what a frame waits for, and for tools. On a thread that is for loading it stands for the
    /// one beside it, whoever made it.
    pub fn shared() -> Self {
        Self(Kind::Shared)
    }

    /// For what may take longer than a frame while a game runs.
    pub fn beside() -> Self {
        Self(Kind::Beside)
    }

    /// No other threads, for comparing with them. What libraries do inside of [`Self::run`] has one
    /// thread.
    pub fn one() -> Self {
        Self(Kind::One)
    }

    /// Threads of its own, for tests and measuring. A program has enough with the others.
    ///
    /// # Panics
    /// If the system has no more threads.
    pub fn new(threads: usize) -> Self {
        let pool = build("own", threads.max(1));
        Self(Kind::Own(Arc::new(pool.expect("threads for a pool"))))
    }

    /// The one that is meant on this thread.
    fn here(&self) -> &Kind {
        match &self.0 {
            Kind::Shared if is_beside() => &Kind::Beside,
            kind => kind,
        }
    }

    /// How many threads it has.
    pub fn size(&self) -> usize {
        match self.here() {
            Kind::Shared => begin_shared(),
            Kind::Beside => beside_pool().map_or(1, ThreadPool::current_num_threads),
            Kind::One => 1,
            Kind::Own(pool) => pool.current_num_threads(),
        }
    }

    /// Does something on a thread of the pool and waits for it. Parallel iterators in there use the
    /// pool. Whoever is on a thread of a pool already stays there, unless this one has threads of its
    /// own.
    pub fn run<T: Send>(&self, work: impl FnOnce() -> T + Send) -> T {
        let inside = rayon::current_thread_index().is_some();
        match self.here() {
            Kind::Shared | Kind::Beside if inside => work(),
            Kind::Shared => shared(work),
            Kind::Beside => match beside_pool() {
                Some(pool) => pool.install(work),
                // Without threads everybody has to do with one pool.
                None => shared(work),
            },
            Kind::One => with_single(|pool| match pool {
                Some(pool) => pool.install(work),
                None => work(),
            }),
            Kind::Own(pool) => pool.install(work),
        }
    }

    fn alone(&self) -> bool {
        matches!(self.0, Kind::One)
    }

    /// Does two things, beside each other if somebody is free.
    pub fn join<A: Send, B: Send>(
        &self,
        a: impl FnOnce() -> A + Send,
        b: impl FnOnce() -> B + Send,
    ) -> (A, B) {
        if self.alone() {
            return (a(), b());
        }
        self.run(|| rayon::join(a, b))
    }

    /// Begins something that nobody waits for yet. Whoever wants the result does the work by itself
    /// if no thread has come to it by then.
    pub fn later<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Later<T> {
        let later = Later::new(work);
        let job = later.job();
        match self.here() {
            Kind::Shared => {
                begin_shared();
                rayon::spawn(job);
            }
            Kind::Beside => match beside_pool() {
                Some(pool) => pool.spawn(job),
                None => rayon::spawn(job),
            },
            Kind::One => {}
            Kind::Own(pool) => pool.spawn(job),
        }
        later
    }

    /// Does the same with each number below `count`. The results are in their order.
    pub fn each<T: Send>(&self, count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
        if count < 2 || self.alone() {
            return (0..count).map(work).collect();
        }
        // Each is a piece of work by itself, as some may take much longer than others.
        self.run(|| {
            let all = (0..count).into_par_iter().with_max_len(1);
            all.map(&work).collect()
        })
    }

    /// Like [`Self::each`] with things that are used up.
    pub fn map<T: Send, R: Send>(&self, items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
        if items.len() < 2 || self.alone() {
            return items.into_iter().map(work).collect();
        }
        self.run(|| {
            let all = items.into_par_iter().with_max_len(1);
            all.map(&work).collect()
        })
    }

    /// Changes every item. At least `grain` of them go to a thread at once, and fewer than twice as
    /// many are not worth waking others.
    pub fn change<T: Send>(&self, items: &mut [T], grain: usize, work: impl Fn(&mut T) + Sync) {
        let grain = grain.max(1);
        if items.len() < 2 * grain || self.alone() {
            return items.iter_mut().for_each(work);
        }
        self.run(|| {
            let all = items.par_iter_mut().with_min_len(grain);
            all.for_each(&work);
        });
    }

    /// Does `work(i)` for each `i` below `count`, whatever happens to the others. If some panic, the
    /// lowest of them is the error.
    pub fn parallel_for(&self, count: usize, work: impl Fn(usize) + Sync) -> Result<(), usize> {
        let first = AtomicUsize::new(usize::MAX);
        let careful = |i| {
            if catch_unwind(AssertUnwindSafe(|| work(i))).is_err() {
                first.fetch_min(i, Ordering::Relaxed);
            }
        };
        if self.alone() {
            (0..count).for_each(careful);
        } else if count > 0 {
            self.run(|| {
                let all = (0..count).into_par_iter().with_max_len(1);
                all.for_each(careful);
            });
        }
        match first.into_inner() {
            usize::MAX => Ok(()),
            lowest => Err(lowest),
        }
    }

    /// Adds up what `map(i)` gives, always in the order of `i`. If some panic, the lowest of them is
    /// the error.
    pub fn parallel_reduce<T: Send>(
        &self,
        count: usize,
        start: T,
        map: impl Fn(usize) -> T + Sync,
        add: impl Fn(T, T) -> T,
    ) -> Result<T, usize> {
        let careful = |i| catch_unwind(AssertUnwindSafe(|| map(i))).map_err(|_| i);
        let mut sum = start;
        // Whoever has a thread of its own to give expects the work there.
        let all = if self.alone() {
            (0..count).map(careful).collect()
        } else {
            self.run(|| {
                let all = (0..count).into_par_iter().with_max_len(1);
                all.map(careful).collect::<Vec<_>>()
            })
        };
        for one in all {
            sum = add(sum, one?);
        }
        Ok(sum)
    }

    /// Work of different kinds beside each other, which may borrow. It ends when all of it is done.
    /// `make` itself runs here.
    pub fn scope<'s, T>(&self, make: impl FnOnce(&Scope<'_, 's>) -> T) -> T {
        let inside = rayon::current_thread_index().is_some();
        match self.here() {
            Kind::Shared | Kind::Beside if inside => rayon::in_place_scope(|s| make(&Scope(s))),
            Kind::Shared => {
                begin_shared();
                rayon::in_place_scope(|scope| make(&Scope(scope)))
            }
            Kind::Beside => match beside_pool() {
                Some(pool) => pool.in_place_scope(|scope| make(&Scope(scope))),
                None => rayon::in_place_scope(|scope| make(&Scope(scope))),
            },
            Kind::One => with_single(|pool| match pool {
                Some(pool) => pool.in_place_scope(|scope| make(&Scope(scope))),
                None => rayon::in_place_scope(|scope| make(&Scope(scope))),
            }),
            Kind::Own(pool) => pool.in_place_scope(|scope| make(&Scope(scope))),
        }
    }
}

/// Where [`Pool::scope`] gets its work.
pub struct Scope<'a, 's>(&'a rayon::Scope<'s>);

impl<'s> Scope<'_, 's> {
    /// It must not wait for others, because they may only begin after it.
    pub fn spawn(&self, work: impl FnOnce() + Send + 's) {
        self.0.spawn(move |_| work());
    }
}

/// [`Pool::scope`] in the pool that this thread is for.
pub fn scope<'s, T>(make: impl FnOnce(&Scope<'_, 's>) -> T) -> T {
    Pool::shared().scope(make)
}

/// Does the same with each number below `count` in the pool that this thread is for. The results are
/// in their order.
pub fn each<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    Pool::shared().each(count, work)
}

/// Whether this thread was begun with [`spawn_beside`] or belongs to [`Pool::beside`].
pub fn is_beside() -> bool {
    BESIDE.get()
}

/// Begins a thread for loading, which may wait for files and other programs. What it computes in
/// parallel goes to [`Pool::beside`].
pub fn spawn_beside<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    let thread = std::thread::Builder::new().name(name.to_owned());
    thread.spawn(move || {
        BESIDE.set(true);
        work()
    })
}
