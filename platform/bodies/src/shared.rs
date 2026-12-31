//! A slice that several threads write to at different places.
//!
//! The constraint graph promises that no two constraints of a colour share a moving body, and the
//! loops over bodies and contacts give each to one thread. The compiler cannot see either, so this is
//! where that promise is made.

use std::cell::UnsafeCell;
use std::marker::PhantomData;

use crate::team::Team;

/// A slice borrowed for as long as threads share it.
pub struct Shared<'a, T> {
    start: *const UnsafeCell<T>,
    len: usize,
    of: PhantomData<&'a [UnsafeCell<T>]>,
}

impl<T> Clone for Shared<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Shared<'_, T> {}

// SAFETY: it only hands out references through functions whose callers promise that nobody else has
// the same element, which is what sending `&mut T` to another thread needs.
unsafe impl<T: Send + Sync> Send for Shared<'_, T> {}
// SAFETY: as above.
unsafe impl<T: Send + Sync> Sync for Shared<'_, T> {}

impl<T> Default for Shared<'_, T> {
    /// Nothing at all.
    fn default() -> Self {
        Self::new(&mut [])
    }
}

impl<'a, T> Shared<'a, T> {
    pub fn new(slice: &'a mut [T]) -> Self {
        Self {
            len: slice.len(),
            start: slice.as_mut_ptr().cast(),
            of: PhantomData,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// # Safety
    /// `i` is below [`Self::len`], and nobody changes that element while the reference lives.
    #[inline(always)]
    pub unsafe fn get(&self, i: usize) -> &'a T {
        debug_assert!(i < self.len);
        // SAFETY: the caller promises both that it is there and that it stays.
        unsafe { &*(*self.start.add(i)).get() }
    }

    /// # Safety
    /// `i` is below [`Self::len`], and nobody else has that element while the reference lives.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get_mut(&self, i: usize) -> &'a mut T {
        debug_assert!(i < self.len);
        // SAFETY: the caller promises both that it is there and that it is theirs alone.
        unsafe { &mut *(*self.start.add(i)).get() }
    }

    /// Where an element is. Using it needs what [`Self::get`] or [`Self::get_mut`] need.
    ///
    /// # Safety
    /// `i` is below [`Self::len`].
    #[inline(always)]
    pub unsafe fn place(&self, i: usize) -> *mut T {
        debug_assert!(i < self.len);
        // SAFETY: the caller promises that it is there.
        unsafe { self.start.add(i).cast_mut().cast() }
    }

    /// All of them, to read.
    ///
    /// # Safety
    /// Nobody changes one while the reference lives.
    #[inline(always)]
    pub unsafe fn all(&self) -> &'a [T] {
        // SAFETY: the caller promises that they stay; `UnsafeCell<T>` lies in memory as `T` does.
        unsafe { std::slice::from_raw_parts(self.start.cast(), self.len) }
    }

    /// The elements from `start` on, `len` of them.
    ///
    /// # Safety
    /// They are all there, and nobody else has one of them while the reference lives.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn part(&self, start: usize, len: usize) -> &'a mut [T] {
        debug_assert!(start + len <= self.len);
        // SAFETY: the caller promises both; `UnsafeCell<T>` lies in memory as `T` does.
        unsafe { std::slice::from_raw_parts_mut(self.start.add(start).cast_mut().cast(), len) }
    }
}

/// Asks for some lines, of 64 bytes, of what is needed soon.
#[inline(always)]
pub(crate) fn fetch<T>(thing: &T, lines: std::ops::Range<usize>) {
    fetch_at(thing, lines);
}

/// [`fetch`] for something that somebody else may be changing: a reference to it would promise that nobody does.
#[inline(always)]
pub(crate) fn fetch_at<T>(thing: *const T, lines: std::ops::Range<usize>) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        let start: *const i8 = thing.cast();
        for line in lines {
            // SAFETY: SSE belongs to x86-64, and asking for memory in advance does nothing else.
            unsafe { _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(64 * line)) };
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = thing;
}

/// Asks for all of it.
#[inline(always)]
pub(crate) fn fetch_whole<T>(thing: &T) {
    fetch(thing, 0..size_of::<T>().div_ceil(64));
}

/// So many go to a thread at once, or more.
const GRAIN: usize = 32;

/// Does `work` with those of `all` that `which` names, side by side, and `beside` meanwhile. What it says about each goes to `out`, in the order of `which`, whose numbers must rise.
///
/// They lie scattered in memory, so the first `lines` of 64 bytes of each are asked for some time before
/// its turn. A little later `soon` gets it, to ask for whatever else `work` will look at.
#[allow(clippy::too_many_arguments)]
pub fn each_of<T: Send + Sync, R: Copy + Default + Send + Sync>(
    team: &mut Team,
    all: &mut [T],
    which: &[u32],
    out: &mut Vec<R>,
    beside: Option<&mut (dyn FnMut() + Send)>,
    lines: usize,
    soon: impl Fn(&T) + Sync,
    work: impl Fn(&mut T) -> R + Sync,
) {
    // Every place gets another value below.
    out.resize(which.len(), R::default());
    assert!(which.is_sorted_by(|a, b| a < b), "a number comes twice");
    assert!(which.last().is_none_or(|&i| (i as usize) < all.len()));
    let (all, results) = (Shared::new(all), Shared::new(out));
    team.ranges(which.len(), GRAIN, beside, |range| {
        let end = range.end;
        for at in range {
            // SAFETY: the numbers rise and the last is in range, as asserted above, so each is there
            // and comes once; each place belongs to one range, and ranges to one thread. This one looks
            // at what is still to come only between two pieces of work.
            unsafe {
                if at + 8 < end {
                    fetch(all.get(which[at + 8] as usize), 0..lines);
                }
                if at + 4 < end {
                    soon(all.get(which[at + 4] as usize));
                }
                *results.get_mut(at) = work(all.get_mut(which[at] as usize));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::with;
    use threads::Pool;

    #[test]
    fn those_that_are_named_are_changed_and_no_others() {
        for pool in [Pool::one(), Pool::new(4)] {
            let mut all: Vec<u32> = (0..1000).collect();
            let which: Vec<u32> = (0..1000).filter(|i| i % 3 == 1).collect();
            let mut out = vec![7; 9];
            with(&pool, |team| {
                each_of(
                    team,
                    &mut all,
                    &which,
                    &mut out,
                    None,
                    1,
                    |_| {},
                    |one| {
                        *one += 5000;
                        *one
                    },
                )
            });
            assert!(out.iter().zip(&which).all(|(&o, &w)| o == w + 5000));
            let changed = all.iter().filter(|&&one| one >= 5000).count();
            assert_eq!(changed, which.len());
        }
    }

    #[test]
    #[should_panic(expected = "twice")]
    fn nobody_is_given_to_two_threads() {
        let mut out = Vec::<u8>::new();
        each_of(
            &mut Team::alone(),
            &mut [1, 2],
            &[1, 1],
            &mut out,
            None,
            1,
            |_| {},
            |_| 0,
        );
    }
}
