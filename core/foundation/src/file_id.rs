//! Platform file identity backed by OS volume and file identifiers rather than timestamps.
//!
//! On Unix, [`FileId`] captures `(st_dev, st_ino)`.
//!
//! On Windows, [`FileId`] captures the 64-bit volume serial number and 128-bit file identifier via
//! `GetFileInformationByHandleEx(FileIdInfo)`, falling back to `GetFileInformationByHandle`
//! (32-bit volume serial number and 64-bit file index) when `FileIdInfo` is unavailable.
//! Path lookups open the entry with zero access rights, full sharing,
//! `FILE_FLAG_OPEN_REPARSE_POINT`, and `FILE_FLAG_BACKUP_SEMANTICS`, so links/junctions are
//! identified as themselves and checking identity never blocks other programs.
//!
//! # Reuse caveat
//!
//! Filesystems can reuse a [`FileId`] after a file is deleted and the last open handle to it
//! closes. Code that needs to detect delete-and-recreate reuse across handle lifetimes must keep
//! an open handle or retain an additional guard such as creation/change time alongside
//! [`FileId`].

use std::fs::File;
use std::io;
use std::path::Path;

/// Unique identity of a filesystem object as reported by the operating system.
///
/// Unknown identities are never represented as a sentinel value: constructors return
/// [`io::Result`] and fail when the OS cannot supply an identifier.
///
/// Note that an identifier can be reused after the object is unlinked and its last handle closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(platform::Id);

impl FileId {
    /// Read the identity of an already-open [`File`] handle.
    pub fn from_file(file: &File) -> io::Result<Self> {
        platform::from_file(file).map(Self)
    }

    /// Read the identity of `path` without following symlinks, junctions, or other reparse points.
    pub fn from_path(path: &Path) -> io::Result<Self> {
        platform::from_path(path).map(Self)
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::fs::{self, Metadata};
    use std::os::unix::fs::MetadataExt;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(super) struct Id {
        dev: u64,
        ino: u64,
    }

    fn from_metadata(meta: &Metadata) -> Id {
        Id {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }

    pub(super) fn from_file(file: &File) -> io::Result<Id> {
        file.metadata().map(|meta| from_metadata(&meta))
    }

    pub(super) fn from_path(path: &Path) -> io::Result<Id> {
        fs::symlink_metadata(path).map(|meta| from_metadata(&meta))
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use core::ffi::c_void;
    use core::mem::size_of;
    use core::ptr::{null, null_mut};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    type Handle = *mut c_void;

    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ID_INFO: i32 = 18;

    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }

    #[repr(C)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: FileTime,
        ft_last_access_time: FileTime,
        ft_last_write_time: FileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    const _: () = assert!(size_of::<FileIdInfo>() == 24);
    const _: () = assert!(size_of::<ByHandleFileInformation>() == 52);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: Handle,
        ) -> Handle;
        fn CloseHandle(h_object: Handle) -> i32;
        fn GetFileInformationByHandle(
            h_file: Handle,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn GetFileInformationByHandleEx(
            h_file: Handle,
            file_information_class: i32,
            lp_file_information: *mut c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    struct HandleGuard(Handle);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            // SAFETY: `HandleGuard` exclusively owns a valid non-null OS handle returned by
            // `CreateFileW` and closes it exactly once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(super) enum Id {
        Id128 { volume: u64, file: [u8; 16] },
        Legacy { volume: u32, index: u64 },
    }

    fn from_handle(handle: Handle) -> io::Result<Id> {
        let mut id_info = FileIdInfo {
            volume_serial_number: 0,
            file_id: [0u8; 16],
        };
        // SAFETY: `handle` is an open file/directory handle borrowed for the duration of this
        // call, `id_info` is valid for writes of `size_of::<FileIdInfo>()` bytes, and
        // `FILE_ID_INFO` matches `FileIdInfo`.
        let ex_ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FILE_ID_INFO,
                (&raw mut id_info).cast::<c_void>(),
                size_of::<FileIdInfo>() as u32,
            )
        };
        if ex_ok != 0 && (id_info.volume_serial_number != 0 || id_info.file_id != [0u8; 16]) {
            return Ok(Id::Id128 {
                volume: id_info.volume_serial_number,
                file: id_info.file_id,
            });
        }

        let mut legacy = ByHandleFileInformation {
            dw_file_attributes: 0,
            ft_creation_time: FileTime {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            ft_last_access_time: FileTime {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            ft_last_write_time: FileTime {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            dw_volume_serial_number: 0,
            n_file_size_high: 0,
            n_file_size_low: 0,
            n_number_of_links: 0,
            n_file_index_high: 0,
            n_file_index_low: 0,
        };
        // SAFETY: `handle` is an open file/directory handle borrowed for the duration of this
        // call and `legacy` is valid for writes of `size_of::<ByHandleFileInformation>()` bytes.
        let legacy_ok = unsafe { GetFileInformationByHandle(handle, &raw mut legacy) };
        if legacy_ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let index =
            (u64::from(legacy.n_file_index_high) << 32) | u64::from(legacy.n_file_index_low);
        if legacy.dw_volume_serial_number == 0 && index == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "filesystem did not report a stable file identifier",
            ));
        }
        Ok(Id::Legacy {
            volume: legacy.dw_volume_serial_number,
            index,
        })
    }

    pub(super) fn from_file(file: &File) -> io::Result<Id> {
        from_handle(file.as_raw_handle())
    }

    pub(super) fn from_path(path: &Path) -> io::Result<Id> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path must not be empty",
            ));
        }
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path must not contain interior NUL bytes",
            ));
        }
        wide.push(0);

        // Zero access rights + full sharing avoids blocking other programs.
        // OPEN_REPARSE_POINT identifies symlinks/junctions as themselves.
        // BACKUP_SEMANTICS allows opening directories.
        // SAFETY: `wide` is NUL-terminated UTF-16, optional pointers are null per Win32 contract.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let guard = HandleGuard(handle);
        from_handle(guard.0)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(super) enum Id {}

    pub(super) fn from_file(_file: &File) -> io::Result<Id> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "file identity is not supported on this platform",
        ))
    }

    pub(super) fn from_path(_path: &Path) -> io::Result<Id> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "file identity is not supported on this platform",
        ))
    }
}
