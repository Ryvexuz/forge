//! A slice that several threads write to at different places.
//!
//! The constraint graph promises that no two constraints of a colour share a moving body, and the
//! loops over bodies and contacts give each to one thread. The compiler cannot see either, so this is
//! where that promise is made.

use std::cell::UnsafeCell;
use std::marker::PhantomData;

use threads::Pool;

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

/// Does `work` with those of `all` that `which` names, side by side, at least `grain` of them on a
/// thread. What it says about each goes to `out`, in the order of `which`, whose numbers must rise.
pub fn each_of<T: Send + Sync, R: Copy + Default + Send + Sync>(
    pool: &Pool,
    all: &mut [T],
    which: &[u32],
    out: &mut Vec<R>,
    grain: usize,
    work: impl Fn(&mut T) -> R + Sync,
) {
    out.clear();
    out.resize(which.len(), R::default());
    assert!(which.is_sorted_by(|a, b| a < b), "a number comes twice");
    assert!(which.last().is_none_or(|&i| (i as usize) < all.len()));
    if which.len() <= grain {
        for (&i, out) in which.iter().zip(out) {
            *out = work(&mut all[i as usize]);
        }
        return;
    }
    let (all, results) = (Shared::new(all), Shared::new(out));
    let done = pool.parallel_for(which.len().div_ceil(grain), |part| {
        let start = part * grain;
        let end = which.len().min(start + grain);
        for (at, &i) in which.iter().enumerate().take(end).skip(start) {
            // SAFETY: the numbers rise and the last is in range, as asserted above, so each is there
            // and comes once; each place belongs to one part, and parts to one thread.
            unsafe { *results.get_mut(at) = work(all.get_mut(i as usize)) };
        }
    });
    assert!(done.is_ok(), "one of them panicked");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn those_that_are_named_are_changed_and_no_others() {
        for pool in [Pool::one(), Pool::new(4)] {
            let mut all: Vec<u32> = (0..1000).collect();
            let which: Vec<u32> = (0..1000).filter(|i| i % 3 == 1).collect();
            let mut out = vec![7; 9];
            each_of(&pool, &mut all, &which, &mut out, 10, |one| {
                *one += 5000;
                *one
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
        each_of(&Pool::one(), &mut [1, 2], &[1, 1], &mut out, 1, |_| 0);
    }
}
