//! A folder rename must also refuse an existing *empty* directory. A prior
//! existence check alone cannot protect a concurrently created destination.
use std::{io, path::Path};

#[cfg(target_os = "linux")]
pub(super) fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::{
        ffi::{CString, c_char, c_int, c_uint},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn renameat2(
            old_fd: c_int,
            old: *const c_char,
            new_fd: c_int,
            new: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    const AT_FDCWD: c_int = -100;
    const RENAME_NOREPLACE: c_uint = 1;
    let old = CString::new(from.as_os_str().as_bytes())?;
    let new = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both NUL-terminated names remain live through this synchronous call.
    if unsafe {
        renameat2(
            AT_FDCWD,
            old.as_ptr(),
            AT_FDCWD,
            new.as_ptr(),
            RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    foundation::path::rename_folder(from, to)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "exclusive project folder publication requires Linux or Windows",
    ))
}
