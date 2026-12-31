//! Memory that a frame needs again in the next one stays with the program.
//!
//! egui makes the lists of triangles of a frame anew each time, megabytes of them on a full screen,
//! and they are the last thing in the program's memory. As the GNU C library comes, it gives them
//! back to the system at the end of every frame and gets them again, page by page and emptied, in
//! the next. In a full graph that took more time than all the rest of the frame.

/// How much free memory stays, in bytes. A frame of a full screen takes 3 to 9 MB. With 8 MB a full
/// graph keeps 9 MB less, but the largest frames get all of their memory anew again.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const STAYS: std::ffi::c_int = 16 << 20;

/// Pieces from this size on are got from the system one by one and given back at once. The lists of
/// a frame are smaller even at 3840 by 2160 pixels. With a larger limit, files that are read stay
/// behind as holes: 4 MB made the level editor keep 40 MB more, 16 MB made it 100 MB.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LARGE: std::ffi::c_int = 3 << 20;

/// For programs with a window. [`crate::app::Runner`] does it itself; a second time changes nothing.
pub fn keep_for_frames() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // From `malloc.h` of the GNU C library.
        const M_TRIM_THRESHOLD: std::ffi::c_int = -1;
        const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
        unsafe extern "C" {
            fn mallopt(what: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for (what, bytes) in [(M_TRIM_THRESHOLD, STAYS), (M_MMAP_THRESHOLD, LARGE)] {
                // SAFETY: `mallopt` takes any two numbers and changes nothing if it does not know
                // them. It holds the lock of the main arena and writes one whole number. A thread
                // that asks for memory meanwhile only compares sizes with it, and either value
                // will do for that.
                unsafe { mallopt(what, bytes) };
            }
        });
    }
}
