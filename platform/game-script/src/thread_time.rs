//! For how long this thread has had a processor.

use std::time::Duration;

/// The time of the thread so far, without that in which it waited, was stopped, or the computer
/// slept. Asking takes far longer than reading the clock. `None` where the system does not tell.
#[cfg(unix)]
pub(crate) fn thread_time() -> Option<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: The call only writes to `time`.
    let done = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    let (whole, rest) = (time.tv_sec.try_into(), time.tv_nsec.try_into());
    (done == 0).then(|| Some(Duration::new(whole.ok()?, rest.ok()?)))?
}

#[cfg(windows)]
pub(crate) fn thread_time() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    const NEVER: FILETIME = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let [mut began, mut ended, mut system, mut own] = [NEVER; 4];
    // SAFETY: The handle stands for this thread and needs no closing. The call only writes to the
    // four times.
    let done = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut began,
            &mut ended,
            &mut system,
            &mut own,
        )
    };
    let time = |time: FILETIME| {
        let steps = u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        // Of 100 ns each.
        Duration::new(steps / 10_000_000, (steps % 10_000_000) as u32 * 100)
    };
    (done != 0).then(|| time(system) + time(own))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn thread_time() -> Option<Duration> {
    None
}
