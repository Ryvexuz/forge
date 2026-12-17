//! Cross-platform dynamic shared-library loader (`LoadLibraryExW`/`LoadLibraryW` on Windows,
//! `dlopen`/`dlsym`/`dlclose` on Unix) for Broadsword native FFI bindings and plugin hosts.

use core::ffi::{CStr, c_void};
use core::fmt;
use std::ffi::CString;
use std::path::{Path, PathBuf};

/// Errors produced when validating, opening, or resolving symbols from a dynamic library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynLibError {
    /// Library path or directory/filename input is empty, invalid, or contains interior NUL bytes.
    InvalidPath { path: PathBuf, detail: String },
    /// No regular file exists at the target library path.
    MissingFile { path: PathBuf },
    /// The OS dynamic loader failed to load the library.
    LoadFailed { path: PathBuf, detail: String },
    /// Requested symbol was not exported or resolved to a null address.
    SymbolNotFound { symbol: String, detail: String },
    /// Symbol name is empty, contains interior NUL bytes, or target type size != pointer size.
    InvalidSymbolName { symbol: String, detail: String },
}

impl fmt::Display for DynLibError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { path, detail } => {
                write!(f, "invalid library path {}: {detail}", path.display())
            }
            Self::MissingFile { path } => {
                write!(f, "missing dynamic library file: {}", path.display())
            }
            Self::LoadFailed { path, detail } => {
                write!(
                    f,
                    "failed to load dynamic library {}: {detail}",
                    path.display()
                )
            }
            Self::SymbolNotFound { symbol, detail } => {
                write!(f, "symbol `{symbol}` not found: {detail}")
            }
            Self::InvalidSymbolName { symbol, detail } => {
                write!(f, "invalid symbol `{symbol}`: {detail}")
            }
        }
    }
}

impl std::error::Error for DynLibError {}

/// Owned handle to a dynamically loaded OS shared library (`.dll` / `.so` / `.dylib`).
///
/// # Thread Safety
/// `DynLib` owns a single OS module handle (`HMODULE` on Windows, `dlopen` handle on Unix).
/// Concurrent [`DynLib::symbol`] lookups across threads are safe (`Send + Sync`):
/// - On Windows, `HMODULE` is a process-wide handle and `GetProcAddress` is safe across threads.
/// - On Unix, `dlopen` handles are process-wide descriptors and `dlsym` / `dlerror` are thread-safe
///   per POSIX.1-2008.
///
/// The handle is released at most once in [`Drop`] (unless leaked via [`DynLib::leak`] or
/// [`DynLib::into_raw`]).
#[derive(Debug)]
pub struct DynLib {
    handle: *mut c_void,
    path: PathBuf,
}

// SAFETY: OS module handles (`HMODULE` / `dlopen`) are process-global handles safe to move
// between threads; ownership is unique and `Drop` frees the handle once.
unsafe impl Send for DynLib {}

// SAFETY: Shared references (`&DynLib`) only perform read-only handle inspection and thread-safe
// `GetProcAddress` / `dlsym` symbol lookups while keeping the handle alive until `&mut self` drop.
unsafe impl Sync for DynLib {}

impl DynLib {
    /// Open a dynamic library from `path`.
    ///
    /// Open a dynamic library from an explicit, absolute, canonicalized regular file path.
    ///
    /// Relative paths, bare library filenames, and `..` traversal segments are refused fail-closed;
    /// use [`DynLib::open_system_library`] for allow-listed OS system libraries.
    pub fn open_path(path: &Path) -> Result<Self, DynLibError> {
        if path.as_os_str().is_empty() {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "path must not be empty".to_string(),
            });
        }
        validate_no_nul(path)?;
        if !path.is_absolute() {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "library path must be absolute; use DynLib::open_system_library for allow-listed OS libraries".to_string(),
            });
        }
        if has_parent_dir(path) {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "library path must be canonical without '..' segments".to_string(),
            });
        }

        let prepared = canonicalize_regular_file(path)?;
        let handle = platform::open(&prepared)?;
        Ok(Self {
            handle,
            path: prepared,
        })
    }

    /// Open a dynamic library located at `dir.join(filename)`.
    ///
    /// Validates that `dir` is an explicit absolute canonical path and `filename` is a single
    /// relative filename without path separators or `..`, canonicalizes the resolved file, and on
    /// Windows searches `dir` for transitive DLL dependencies via
    /// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`.
    pub fn open_in_dir(dir: &Path, filename: &str) -> Result<Self, DynLibError> {
        if dir.as_os_str().is_empty() {
            return Err(DynLibError::InvalidPath {
                path: dir.to_path_buf(),
                detail: "directory must not be empty".to_string(),
            });
        }
        validate_no_nul(dir)?;
        if !dir.is_absolute() {
            return Err(DynLibError::InvalidPath {
                path: dir.to_path_buf(),
                detail: "directory must be absolute".to_string(),
            });
        }
        if has_parent_dir(dir) {
            return Err(DynLibError::InvalidPath {
                path: dir.to_path_buf(),
                detail: "directory must be canonical without '..' segments".to_string(),
            });
        }
        if filename.is_empty() || filename.contains('\0') {
            return Err(DynLibError::InvalidPath {
                path: dir.join(filename),
                detail: "filename must be non-empty and must not contain NUL bytes".to_string(),
            });
        }
        if !is_single_normal_filename(filename) {
            return Err(DynLibError::InvalidPath {
                path: dir.join(filename),
                detail:
                    "filename must be a single relative file name without path separators or '..'"
                        .to_string(),
            });
        }

        let clean_dir = canonicalize_existing_dir(dir, filename)?;
        let candidate = canonicalize_regular_file(&clean_dir.join(filename))?;
        let handle = platform::open(&candidate)?;
        Ok(Self {
            handle,
            path: candidate,
        })
    }

    /// Open an allow-listed OS system library exclusively from the system directory.
    ///
    /// On Windows, resolves via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)`.
    /// Bare names outside the allow-list are refused fail-closed.
    pub fn open_system_library(name: &str) -> Result<Self, DynLibError> {
        if name.is_empty() || name.contains('\0') {
            return Err(DynLibError::InvalidPath {
                path: PathBuf::from(name),
                detail: "system library name must be non-empty and must not contain NUL bytes"
                    .to_string(),
            });
        }
        if !is_single_normal_filename(name) {
            return Err(DynLibError::InvalidPath {
                path: PathBuf::from(name),
                detail: "system library name must be a bare filename without path separators"
                    .to_string(),
            });
        }
        if !is_allowlisted_system_library(name) {
            return Err(DynLibError::InvalidPath {
                path: PathBuf::from(name),
                detail: format!(
                    "system library '{name}' is not in the OS system library allow-list"
                ),
            });
        }

        let handle = platform::open_system(name)?;
        Ok(Self {
            handle,
            path: PathBuf::from(name),
        })
    }

    /// Look up an exported symbol by NUL-terminated C name and cast its address to `T`.
    ///
    /// Validates that `name` is non-empty and `size_of::<T>() == size_of::<*const c_void>()`,
    /// returning [`DynLibError::SymbolNotFound`] if the symbol is missing or resolves to null.
    ///
    /// # Safety
    /// `T` must be an ABI-compatible C function pointer (e.g. `unsafe extern "C" fn(...) -> ...`)
    /// or pointer type matching the exported symbol's signature and calling convention.
    pub unsafe fn symbol<T: Copy>(&self, name: &CStr) -> Result<T, DynLibError> {
        if name.to_bytes().is_empty() {
            return Err(DynLibError::InvalidSymbolName {
                symbol: String::new(),
                detail: "symbol name must not be empty".to_string(),
            });
        }
        let ptr_size = core::mem::size_of::<*const c_void>();
        let target_size = core::mem::size_of::<T>();
        if target_size != ptr_size {
            return Err(DynLibError::InvalidSymbolName {
                symbol: name.to_string_lossy().into_owned(),
                detail: format!("target type size {target_size} != pointer size {ptr_size}"),
            });
        }

        // SAFETY: `self.handle` is a valid non-null OS module handle owned by `self` and
        // `name` is a valid NUL-terminated C string.
        let addr = unsafe { platform::symbol(self.handle, name) }?;
        if addr.is_null() {
            return Err(DynLibError::SymbolNotFound {
                symbol: name.to_string_lossy().into_owned(),
                detail: "symbol resolved to null".to_string(),
            });
        }
        // SAFETY: `addr` is non-null and `size_of::<T>() == size_of::<*const c_void>()`; caller
        // guarantees `T` is a compatible C pointer/fn-pointer type.
        Ok(unsafe { core::mem::transmute_copy::<*const c_void, T>(&addr) })
    }

    /// Convenience wrapper around [`DynLib::symbol`] taking a `&str` symbol name.
    ///
    /// Rejects empty strings or strings containing interior NUL bytes with
    /// [`DynLibError::InvalidSymbolName`].
    ///
    /// # Safety
    /// Same requirements as [`DynLib::symbol`].
    pub unsafe fn symbol_str<T: Copy>(&self, name: &str) -> Result<T, DynLibError> {
        if name.is_empty() {
            return Err(DynLibError::InvalidSymbolName {
                symbol: String::new(),
                detail: "symbol name must not be empty".to_string(),
            });
        }
        let c_name = CString::new(name).map_err(|_| DynLibError::InvalidSymbolName {
            symbol: name.to_string(),
            detail: "symbol name contains interior NUL byte".to_string(),
        })?;
        // SAFETY: Caller upholds `DynLib::symbol` invariants for `T`.
        unsafe { self.symbol(&c_name) }
    }

    /// Returns the prepared path used to open this library.
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the underlying OS module handle (`HMODULE` on Windows, `dlopen` handle on Unix).
    ///
    /// # Safety
    /// The handle remains valid only while `self` is alive (or indefinitely after [`DynLib::leak`]
    /// / [`DynLib::into_raw`]). Callers must not close or unload the handle externally while owned.
    #[inline]
    pub unsafe fn raw_handle(&self) -> *mut c_void {
        self.handle
    }

    /// Leaks this library handle for the remainder of the process lifetime without running `Drop`,
    /// returning a `'static` reference suitable for `OnceLock` process-wide bindings without
    /// risking double-free.
    #[inline]
    pub fn leak(self) -> &'static Self {
        Box::leak(Box::new(self))
    }

    /// Consumes `self` without unloading the module and returns the raw OS handle.
    #[inline]
    pub fn into_raw(self) -> *mut c_void {
        let handle = self.handle;
        core::mem::forget(self);
        handle
    }
}

impl Drop for DynLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `platform::open` and has not been closed yet.
            unsafe {
                platform::close(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

fn validate_no_nul(path: &Path) -> Result<(), DynLibError> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        if path.as_os_str().encode_wide().any(|u| u == 0) {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "path contains interior NUL".to_string(),
            });
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().as_bytes().contains(&0) {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "path contains interior NUL".to_string(),
            });
        }
    }
    Ok(())
}

fn has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
}

fn is_single_normal_filename(name: &str) -> bool {
    if name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn is_allowlisted_system_library(name: &str) -> bool {
    #[cfg(windows)]
    {
        const ALLOWED_WINDOWS_SYSTEM_DLLS: &[&str] = &[
            "kernel32.dll",
            "user32.dll",
            "gdi32.dll",
            "advapi32.dll",
            "ntdll.dll",
            "shell32.dll",
            "ole32.dll",
            "oleaut32.dll",
            "winmm.dll",
            "psapi.dll",
            "ws2_32.dll",
            "bcrypt.dll",
            "secur32.dll",
            "mfplat.dll",
            "mfreadwrite.dll",
        ];
        ALLOWED_WINDOWS_SYSTEM_DLLS
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed))
    }
    #[cfg(unix)]
    {
        const ALLOWED_UNIX_SYSTEM_LIBS: &[&str] = &[
            "libc.so.6",
            "libc.so",
            "libdl.so.2",
            "libm.so.6",
            "libpthread.so.0",
            "libSystem.B.dylib",
            "libva.so.2",
            "libva-drm.so.2",
            "libcuda.so.1",
            "libnvcuvid.so.1",
        ];
        ALLOWED_UNIX_SYSTEM_LIBS.contains(&name)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = name;
        false
    }
}

fn canonicalize_existing_dir(dir: &Path, filename: &str) -> Result<PathBuf, DynLibError> {
    let canon = std::fs::canonicalize(dir).map_err(|e| {
        let joined = strip_windows_verbatim_path(&dir.join(filename));
        if e.kind() == std::io::ErrorKind::NotFound {
            DynLibError::MissingFile { path: joined }
        } else {
            DynLibError::InvalidPath {
                path: dir.to_path_buf(),
                detail: format!("failed to canonicalize directory: {e}"),
            }
        }
    })?;
    if !canon.is_dir() {
        return Err(DynLibError::InvalidPath {
            path: strip_windows_verbatim_path(&canon),
            detail: "directory path is not a directory".to_string(),
        });
    }
    Ok(strip_windows_verbatim_path(&canon))
}

fn canonicalize_regular_file(path: &Path) -> Result<PathBuf, DynLibError> {
    let display_path = strip_windows_verbatim_path(path);
    let canon = std::fs::canonicalize(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DynLibError::MissingFile { path: display_path }
        } else {
            DynLibError::InvalidPath {
                path: display_path,
                detail: format!("failed to canonicalize library path: {e}"),
            }
        }
    })?;
    let clean = strip_windows_verbatim_path(&canon);
    if !clean.is_file() {
        return Err(DynLibError::InvalidPath {
            path: clean,
            detail: "path is not a regular file".to_string(),
        });
    }
    Ok(clean)
}

#[cfg(windows)]
fn strip_windows_verbatim_path(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let mut wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
        .collect();

    // `\\?\UNC\server\share\...` -> `\\server\share\...`
    if wide.len() >= 8
        && wide[0] == b'\\' as u16
        && wide[1] == b'\\' as u16
        && wide[2] == b'?' as u16
        && wide[3] == b'\\' as u16
        && (wide[4] == b'U' as u16 || wide[4] == b'u' as u16)
        && (wide[5] == b'N' as u16 || wide[5] == b'n' as u16)
        && (wide[6] == b'C' as u16 || wide[6] == b'c' as u16)
        && wide[7] == b'\\' as u16
    {
        let mut unc = vec![b'\\' as u16, b'\\' as u16];
        unc.extend_from_slice(&wide[8..]);
        wide = unc;
    } else if wide.len() >= 6
        && wide[0] == b'\\' as u16
        && wide[1] == b'\\' as u16
        && wide[2] == b'?' as u16
        && wide[3] == b'\\' as u16
        && u8::try_from(wide[4]).is_ok_and(|c| c.is_ascii_alphabetic())
        && wide[5] == b':' as u16
    {
        // `\\?\C:\...` -> `C:\...`
        wide.drain(..4);
    }

    PathBuf::from(OsString::from_wide(&wide))
}

#[cfg(not(windows))]
fn strip_windows_verbatim_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

#[cfg(windows)]
mod platform {
    use super::*;
    use core::ptr::null_mut;
    use std::os::windows::ffi::OsStrExt;

    type HModule = *mut c_void;
    type FarProc = *const c_void;

    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(lpLibFileName: *const u16, hFile: *mut c_void, dwFlags: u32) -> HModule;
        fn GetProcAddress(hModule: HModule, lpProcName: *const u8) -> FarProc;
        fn FreeLibrary(hLibModule: HModule) -> i32;
        fn GetLastError() -> u32;
    }

    pub(super) fn open(path: &Path) -> Result<*mut c_void, DynLibError> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() || wide.contains(&0) {
            return Err(DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "invalid UTF-16 path".to_string(),
            });
        }
        wide.push(0);

        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        // SAFETY: `wide` is NUL-terminated UTF-16 and `hFile` must be null per Win32 contract.
        let handle = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), flags) };
        if handle.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failed call.
            let err = unsafe { GetLastError() };
            return Err(DynLibError::LoadFailed {
                path: path.to_path_buf(),
                detail: format!("LoadLibraryExW failed with Win32 error {err}"),
            });
        }

        Ok(handle)
    }

    pub(super) fn open_system(name: &str) -> Result<*mut c_void, DynLibError> {
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        if wide.is_empty() || wide.contains(&0) {
            return Err(DynLibError::InvalidPath {
                path: PathBuf::from(name),
                detail: "invalid UTF-16 system library name".to_string(),
            });
        }
        wide.push(0);

        // SAFETY: `wide` is NUL-terminated UTF-16, `hFile` is null, and `LOAD_LIBRARY_SEARCH_SYSTEM32`
        // restricts resolution strictly to System32 for allow-listed OS libraries.
        let handle =
            unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if handle.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failed call.
            let err = unsafe { GetLastError() };
            return Err(DynLibError::LoadFailed {
                path: PathBuf::from(name),
                detail: format!("LoadLibraryExW(SYSTEM32) failed with Win32 error {err}"),
            });
        }

        Ok(handle)
    }

    pub(super) unsafe fn symbol(
        handle: *mut c_void,
        name: &CStr,
    ) -> Result<*const c_void, DynLibError> {
        // SAFETY: `handle` is an active HMODULE and `name` is a NUL-terminated C string.
        let addr = unsafe { GetProcAddress(handle, name.as_ptr().cast::<u8>()) };
        if addr.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failed call.
            let err = unsafe { GetLastError() };
            return Err(DynLibError::SymbolNotFound {
                symbol: name.to_string_lossy().into_owned(),
                detail: format!("GetProcAddress failed with Win32 error {err}"),
            });
        }
        Ok(addr)
    }

    pub(super) unsafe fn close(handle: *mut c_void) {
        // SAFETY: `handle` was returned by LoadLibraryExW and is owned by `DynLib`.
        unsafe {
            let _ = FreeLibrary(handle);
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use core::ffi::{c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    const RTLD_NOW: c_int = 2;
    const RTLD_LOCAL: c_int = 0;

    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *const c_char;
    }

    fn last_dlerror(fallback: &str) -> String {
        // SAFETY: `dlerror` returns a thread-local NUL-terminated string or null.
        let err_ptr = unsafe { dlerror() };
        if err_ptr.is_null() {
            fallback.to_string()
        } else {
            // SAFETY: Non-null `dlerror` pointer is a valid NUL-terminated C string.
            unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }

    pub(super) fn open(path: &Path) -> Result<*mut c_void, DynLibError> {
        let c_path =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| DynLibError::InvalidPath {
                path: path.to_path_buf(),
                detail: "path contains interior NUL".to_string(),
            })?;
        // SAFETY: `c_path` is a NUL-terminated filesystem path.
        let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if handle.is_null() {
            return Err(DynLibError::LoadFailed {
                path: path.to_path_buf(),
                detail: last_dlerror("dlopen returned null"),
            });
        }
        Ok(handle)
    }

    pub(super) fn open_system(name: &str) -> Result<*mut c_void, DynLibError> {
        let c_name = CString::new(name).map_err(|_| DynLibError::InvalidPath {
            path: PathBuf::from(name),
            detail: "system library name contains interior NUL".to_string(),
        })?;
        // SAFETY: `c_name` is an allow-listed NUL-terminated system library name.
        let handle = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if handle.is_null() {
            return Err(DynLibError::LoadFailed {
                path: PathBuf::from(name),
                detail: last_dlerror("dlopen returned null"),
            });
        }
        Ok(handle)
    }

    pub(super) unsafe fn symbol(
        handle: *mut c_void,
        name: &CStr,
    ) -> Result<*const c_void, DynLibError> {
        // Clear any stale error before `dlsym`.
        // SAFETY: `dlerror` is safe to call with no arguments.
        let _ = unsafe { dlerror() };
        // SAFETY: `handle` is an active dlopen handle and `name` is NUL-terminated.
        let addr = unsafe { dlsym(handle, name.as_ptr()) };
        if addr.is_null() {
            return Err(DynLibError::SymbolNotFound {
                symbol: name.to_string_lossy().into_owned(),
                detail: last_dlerror("dlsym returned null"),
            });
        }
        Ok(addr.cast_const())
    }

    pub(super) unsafe fn close(handle: *mut c_void) {
        // SAFETY: `handle` was returned by `dlopen` and is owned by `DynLib`.
        unsafe {
            let _ = dlclose(handle);
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use super::*;

    pub(super) fn open(path: &Path) -> Result<*mut c_void, DynLibError> {
        Err(DynLibError::LoadFailed {
            path: path.to_path_buf(),
            detail: "dynamic library loading is unsupported on this platform".to_string(),
        })
    }

    pub(super) fn open_system(name: &str) -> Result<*mut c_void, DynLibError> {
        Err(DynLibError::LoadFailed {
            path: PathBuf::from(name),
            detail: "dynamic library loading is unsupported on this platform".to_string(),
        })
    }

    pub(super) unsafe fn symbol(
        _handle: *mut c_void,
        name: &CStr,
    ) -> Result<*const c_void, DynLibError> {
        Err(DynLibError::SymbolNotFound {
            symbol: name.to_string_lossy().into_owned(),
            detail: "dynamic library loading is unsupported on this platform".to_string(),
        })
    }

    pub(super) unsafe fn close(_handle: *mut c_void) {}
}
