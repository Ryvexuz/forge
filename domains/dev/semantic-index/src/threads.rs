//! Work on many files at the same time.

use std::num::NonZero;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

/// As much as the main thread of a program has, because deeply nested code is walked recursively.
const STACK: usize = 8 << 20;

/// What `work` makes of each of the `items`, in their order. About `count` of them are expected.
///
/// The items are taken one after another on this thread, and only a few of them wait for one of
/// the others. So whoever ends them early has little to wait for.
pub(crate) fn in_order<T: Send, R: Send>(
    count: usize,
    items: impl Iterator<Item = T>,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let threads = thread::available_parallelism().map_or(1, NonZero::get);
    let threads = threads.min(count);
    if threads < 2 {
        return items.map(work).collect();
    }
    let work = &work;
    let mut done = thread::scope(|scope| {
        let (send, receive) = sync_channel::<(usize, T)>(threads);
        // It belongs to the threads alone: if all of them panic, nobody waits for them.
        let receive = Arc::new(Mutex::new(receive));
        let threads: Vec<_> = (0..threads)
            .map(|_| {
                let receive = receive.clone();
                let run = move || {
                    let mut own = Vec::new();
                    loop {
                        let next = receive
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv();
                        let Ok((at, item)) = next else {
                            return own;
                        };
                        own.push((at, work(item)));
                    }
                };
                let builder = thread::Builder::new().stack_size(STACK);
                builder.spawn_scoped(scope, run).expect("a thread starts")
            })
            .collect();
        drop(receive);
        for item in items.enumerate() {
            if send.send(item).is_err() {
                break;
            }
        }
        drop(send);
        let mut done = Vec::with_capacity(count);
        for thread in threads {
            match thread.join() {
                Ok(own) => done.extend(own),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_the_order_of_what_they_are_of() {
        // The first ones take longest.
        let work = |n: u64| {
            thread::sleep(std::time::Duration::from_micros((200 - n) * 10));
            n * 2
        };
        let all: Vec<u64> = (0..200).map(|n| n * 2).collect();
        assert_eq!(in_order(200, 0..200, work), all);
        // The number is only a guess.
        assert_eq!(in_order(3, 0..200, work), all);
        assert_eq!(in_order(500, 0..200, work), all);
        assert_eq!(in_order(0, 0..0, work), []);
    }

    #[test]
    #[should_panic(expected = "one of them")]
    fn a_panic_is_not_lost() {
        in_order(1000, 0..1000, |_| panic!("one of them"));
    }
}
