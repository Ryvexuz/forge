//! Threads for work whose items do not depend on each other. Every item is
//! computed from data that no item changes, so the number of threads changes
//! how long it takes and nothing else.

use rayon::prelude::*;

pub(crate) struct Workers {
    pool: Option<rayon::ThreadPool>,
    threads: usize,
}

impl Workers {
    /// `threads` of 0 or 1 works on the calling thread.
    pub(crate) fn new(threads: usize) -> Self {
        let threads = threads.clamp(1, 64);
        let pool = if threads > 1 {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .ok()
        } else {
            None
        };
        Self { pool, threads }
    }

    pub(crate) fn threads(&self) -> usize {
        self.threads
    }

    /// One result per item, in the order of the items.
    pub(crate) fn map<T: Sync, R: Send>(
        &self,
        items: &[T],
        grain: usize,
        work: impl Fn(&T) -> R + Sync + Send,
    ) -> Vec<R> {
        match &self.pool {
            Some(pool) if items.len() > grain => pool.install(|| {
                items
                    .par_iter()
                    .with_min_len(grain.max(1))
                    .map(&work)
                    .collect()
            }),
            _ => items.iter().map(work).collect(),
        }
    }

    /// Like [`Self::map`], for items that the work uses up.
    pub(crate) fn map_owned<T: Send, R: Send>(
        &self,
        items: Vec<T>,
        work: impl Fn(T) -> R + Sync + Send,
    ) -> Vec<R> {
        match &self.pool {
            Some(pool) if items.len() > 1 => {
                pool.install(|| items.into_par_iter().map(&work).collect())
            }
            _ => items.into_iter().map(work).collect(),
        }
    }

    pub(crate) fn for_each<T: Send>(
        &self,
        items: &mut [T],
        grain: usize,
        work: impl Fn(&mut T) + Sync + Send,
    ) {
        match &self.pool {
            Some(pool) if items.len() > grain => pool.install(|| {
                items
                    .par_iter_mut()
                    .with_min_len(grain.max(1))
                    .for_each(&work);
            }),
            _ => items.iter_mut().for_each(work),
        }
    }
}
