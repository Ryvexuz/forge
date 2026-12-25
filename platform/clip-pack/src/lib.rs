//! Clips of figures in little memory, packed and read by the
//! [Animation Compression Library](https://github.com/nfrechette/acl) (MIT), which Unreal Engine
//! uses too.
//!
//! What matters is where the skin is in the end. So a joint is as exact as it has to be for all that
//! hangs on it to stay within a given distance of where it was.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;

/// Place, turn (x, y, z, w) and size of a joint next to its parent.
pub type Joint<T> = [T; 10];

/// What a clip was before it is packed.
#[derive(Clone, Copy, Debug)]
pub struct Moments<'a> {
    /// The joint that each one hangs on, by place. Parents come before their children.
    pub parents: &'a [Option<usize>],
    /// How far from each joint the skin is that it moves, in the lengths of its own space.
    pub reach: &'a [f32],
    /// Moments per second.
    pub rate: f32,
    /// All joints of the first moment, then all of the next.
    pub values: &'a [Joint<f32>],
}

/// Moments of a whole figure at even times.
#[derive(Debug)]
pub struct Packed {
    data: NonNull<c_void>,
    size: u32,
    joints: usize,
    seconds: f32,
}

// SAFETY: the memory belongs to this value alone, nothing changes it after it was made, and it is freed
// with the C library's allocator, which any thread may do.
unsafe impl Send for Packed {}
// SAFETY: as above, reading takes nothing but the memory.
unsafe impl Sync for Packed {}

unsafe extern "C" {
    fn clip_pack_new(
        joints: u32,
        parents: *const i32,
        reach: *const f32,
        precision: f32,
        moments: u32,
        rate: f32,
        values: *const f32,
        size: *mut u32,
        problem: *mut *const c_char,
    ) -> *mut c_void;
    fn clip_pack_free(packed: *mut c_void, size: u32);
    fn clip_pack_sample(packed: *const c_void, seconds: f32, out: *mut f64);
}

impl Packed {
    /// Packs moments so that nothing within the reach of a joint is further than `precision` from
    /// where it was, in the lengths of the outermost space.
    pub fn new(of: Moments<'_>, precision: f32) -> Result<Self, String> {
        let Moments {
            parents,
            reach,
            rate,
            values,
        } = of;
        let joints = parents.len();
        let good = |value: f32| value.is_finite() && value > 0.0;
        if joints == 0
            || reach.len() != joints
            || values.is_empty()
            || !values.len().is_multiple_of(joints)
        {
            return Err("every moment needs all joints".to_owned());
        }
        if !good(rate) || !good(precision) || !reach.iter().all(|reach| good(*reach)) {
            return Err("rate, precision and reach must be more than zero".to_owned());
        }
        if values.iter().flatten().any(|value| !value.is_finite()) {
            return Err("a moment has numbers that are none".to_owned());
        }
        let above = parents
            .iter()
            .enumerate()
            .map(|(joint, parent)| match parent {
                Some(parent) if *parent < joint => Ok(*parent as i32),
                Some(_) => Err("a joint comes before its parent".to_owned()),
                None => Ok(-1),
            });
        let above = above.collect::<Result<Vec<i32>, _>>()?;
        let moments = values.len() / joints;
        let count = u32::try_from(moments).map_err(|_| "too many moments")?;
        let (mut size, mut problem) = (0, std::ptr::null());
        // SAFETY: the lists have as many entries as the numbers say, as checked above, and are only
        // read. A joint is ten numbers in a row.
        let data = unsafe {
            clip_pack_new(
                joints as u32,
                above.as_ptr(),
                reach.as_ptr(),
                precision,
                count,
                rate,
                values.as_ptr().cast(),
                &mut size,
                &mut problem,
            )
        };
        match NonNull::new(data) {
            Some(data) => Ok(Self {
                data,
                size,
                joints,
                seconds: (moments - 1) as f32 / rate,
            }),
            None if problem.is_null() => Err("it cannot be packed".to_owned()),
            // SAFETY: it is a text in the library, which stays.
            None => Err(unsafe { CStr::from_ptr(problem) }
                .to_string_lossy()
                .into_owned()),
        }
    }

    /// Bytes in memory.
    pub fn size(&self) -> usize {
        self.size as usize
    }

    pub fn joints(&self) -> usize {
        self.joints
    }

    /// From the first moment to the last.
    pub fn seconds(&self) -> f32 {
        self.seconds
    }

    /// Writes the pose at a time since the first moment. Before that and after the last one it is
    /// as there.
    pub fn sample(&self, seconds: f32, out: &mut [Joint<f64>]) {
        assert_eq!(out.len(), self.joints, "one entry for each joint");
        let seconds = if seconds > 0.0 {
            seconds.min(self.seconds)
        } else {
            0.0
        };
        // SAFETY: `data` is a clip that `clip_pack_new` made, and there is room for ten numbers for
        // each of its joints.
        unsafe { clip_pack_sample(self.data.as_ptr(), seconds, out.as_mut_ptr().cast()) }
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        // SAFETY: it was made with that size by the same allocator and is not used any more.
        unsafe { clip_pack_free(self.data.as_ptr(), self.size) }
    }
}
