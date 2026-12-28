//! What the allocator of the system does with memory that nobody needs any more.

/// Blocks from this size on, in bytes, have pages of their own.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LARGE: std::ffi::c_int = 1 << 20;

/// Lets large blocks go back to the system as soon as they are free. A program calls this once at
/// its beginning.
///
/// The GNU C library does that by itself only until the first large block is freed. After that it
/// takes blocks of that size, up to 32 MB, from heaps that each thread has, and what lies between
/// smaller blocks there stays with the program. Loading a level reads and unpacks files of many
/// megabytes on all threads. Afterwards such gaps took 530 MB in Bistro, and in the wood as much
/// as the game itself.
pub fn give_back_large_blocks() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::ffi::c_int;
        const M_MMAP_THRESHOLD: c_int = -3;
        unsafe extern "C" {
            fn mallopt(what: c_int, value: c_int) -> c_int;
        }
        // SAFETY: the GNU C library has this function with these types and allows it at any time.
        // If it refuses, everything stays as it was.
        unsafe { mallopt(M_MMAP_THRESHOLD, LARGE) };
    }
}
