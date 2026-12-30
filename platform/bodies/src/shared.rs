//! A slice that several threads write to at different places.
//!
//! The constraint graph promises that no two constraints of a colour share a moving body, and the
//! loops over bodies and contacts give each to one thread. The compiler cannot see either, so this is
//! where that promise is made.

use std::cell::UnsafeCell;
use std::marker::PhantomData;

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
