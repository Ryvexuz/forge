//! What the allocator of the system does with memory that nobody needs any more.

/// Gives what is free between blocks that are in use back to the system. For somebody who has just
/// let go of much and goes on with something else, on a thread that may take some milliseconds.
///
/// The GNU C library keeps such gaps for the next blocks of its size, and that is good while a level
/// loads: taking the memory from the system each time makes the Bistro start a third slower. After its
/// pictures were compressed for the first time, 400 MB stayed with the program for nothing, and 40 of
/// 500 MB after a level was read whose pictures were compressed before. Giving those back takes 16 ms.
pub fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(keep: usize) -> std::ffi::c_int;
        }
        // SAFETY: the GNU C library has this function with these types and allows it at any time and
        // on every thread. It takes nothing away that is in use.
        unsafe { malloc_trim(0) };
    }
}
