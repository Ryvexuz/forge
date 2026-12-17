//! Dynamic plugin loader (`LoadLibraryExW`/`GetProcAddress`/`FreeLibrary` on Windows,
//! `dlopen`/`dlsym`/`dlclose` on Unix) for `plugin_host`.
//!
//! Note: `editor-shell` enforces a zero-dependency structure invariant (`tests/structure.rs`), so
//! this loader intentionally mirrors `foundation::dynlib::DynLib`'s fail-closed OS loader
//! contract without adding external crate dependencies.

use crate::plugin_abi::{AbiError, NegotiatedAbi};
use core::fmt;
use std::path::Path;

pub type SafeSendFn = fn(&[u8]) -> i32;
pub type SafeLogFn = fn(u32, &str);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DllError {
    UnsupportedPlatform,
    InvalidPath(String),
    FileNotFound(String),
    LoadFailed(u32),
    LoadFailedMsg(String),
    SymbolMissing(&'static str),
    EntryError(i32),
    Abi(AbiError),
    CallbackMissing(&'static str),
    CallbackFailed { name: &'static str, code: i32 },
}

impl fmt::Display for DllError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => write!(f, "DLL plugin loading unsupported on this OS"),
            Self::InvalidPath(p) => write!(f, "invalid plugin DLL path: {p}"),
            Self::FileNotFound(p) => write!(f, "plugin DLL not found: {p}"),
            Self::LoadFailed(err) => write!(f, "LoadLibraryExW failed with Win32 error {err}"),
            Self::LoadFailedMsg(msg) => write!(f, "dlopen failed: {msg}"),
            Self::SymbolMissing(s) => write!(f, "missing required export '{s}'"),
            Self::EntryError(c) => write!(f, "bs_plugin_entry returned error code {c}"),
            Self::Abi(e) => write!(f, "{e}"),
            Self::CallbackMissing(s) => write!(f, "plugin table missing callback '{s}'"),
            Self::CallbackFailed { name, code } => {
                write!(f, "plugin callback '{name}' failed with code {code}")
            }
        }
    }
}

impl std::error::Error for DllError {}

impl From<AbiError> for DllError {
    fn from(e: AbiError) -> Self {
        Self::Abi(e)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::plugin_abi::{
        AbiVersion, BS_ABI_MAJOR, BS_ABI_MINOR, BS_ERR_INVALID_ARG, BS_OK, BsBuf, BsHostV1,
        BsPluginV1, negotiate,
    };
    use core::ffi::{c_char, c_void};
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, PathBuf};

    type Hmodule = isize;
    type EntryFn = unsafe extern "C" fn(*const BsHostV1, *mut BsPluginV1) -> i32;

    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(lpLibFileName: *const u16, hFile: *mut c_void, dwFlags: u32) -> Hmodule;
        fn GetProcAddress(hModule: Hmodule, lpProcName: *const c_char) -> *const c_void;
        fn FreeLibrary(hModule: Hmodule) -> i32;
        fn GetLastError() -> u32;
        fn SetErrorMode(uMode: u32) -> u32;
    }

    fn strip_windows_verbatim_path(path: &Path) -> PathBuf {
        let mut wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
            .collect();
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
            wide.drain(..4);
        }
        PathBuf::from(OsString::from_wide(&wide))
    }

    fn canonicalize_plugin_path(dll_path: &Path) -> Result<PathBuf, DllError> {
        if dll_path.as_os_str().is_empty() {
            return Err(DllError::InvalidPath("path must not be empty".to_string()));
        }
        if dll_path.as_os_str().encode_wide().any(|u| u == 0) {
            return Err(DllError::InvalidPath(
                "path contains interior NUL".to_string(),
            ));
        }
        if !dll_path.is_absolute() {
            return Err(DllError::InvalidPath(format!(
                "plugin path must be absolute: {}",
                dll_path.display()
            )));
        }
        if dll_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(DllError::InvalidPath(format!(
                "plugin path must be canonical without '..': {}",
                dll_path.display()
            )));
        }
        let canon = std::fs::canonicalize(dll_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DllError::FileNotFound(dll_path.display().to_string())
            } else {
                DllError::InvalidPath(format!("{}: {e}", dll_path.display()))
            }
        })?;
        let clean = strip_windows_verbatim_path(&canon);
        if !clean.is_file() {
            return Err(DllError::InvalidPath(format!(
                "plugin path is not a regular file: {}",
                clean.display()
            )));
        }
        Ok(clean)
    }

    const SEM_FAILCRITICALERRORS: u32 = 0x0001;
    const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;

    struct HostCallbacks {
        on_send: SafeSendFn,
        on_log: SafeLogFn,
    }

    extern "C" fn trampoline_send(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32 {
        if ctx.is_null() || (bytes.is_null() && len > 0) {
            return BS_ERR_INVALID_ARG;
        }
        // SAFETY: `ctx` points to a heap-allocated `HostCallbacks` owned by `LoadedPlugin`
        // for the entire lifetime of the loaded plugin.
        let cb = unsafe { &*(ctx as *const HostCallbacks) };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: Plugin C ABI contract requires `bytes` to be readable for `len` bytes
            // during synchronous `host.send(...)`.
            unsafe { core::slice::from_raw_parts(bytes, len) }
        };
        (cb.on_send)(slice)
    }

    extern "C" fn trampoline_log(ctx: *mut c_void, level: u32, msg: *const u8, len: usize) {
        if ctx.is_null() || (msg.is_null() && len > 0) {
            return;
        }
        // SAFETY: `ctx` points to `HostCallbacks` owned by `LoadedPlugin`.
        let cb = unsafe { &*(ctx as *const HostCallbacks) };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: Plugin C ABI contract requires `msg` to be readable for `len` bytes
            // during synchronous `host.log(...)`.
            unsafe { core::slice::from_raw_parts(msg, len) }
        };
        let text = String::from_utf8_lossy(slice);
        (cb.on_log)(level, &text);
    }

    pub struct LoadedPlugin {
        module: Hmodule,
        table: BsPluginV1,
        negotiated: NegotiatedAbi,
        _callbacks: Box<HostCallbacks>,
    }

    impl LoadedPlugin {
        pub fn load(
            dll_path: &Path,
            on_send: SafeSendFn,
            on_log: SafeLogFn,
        ) -> Result<Self, DllError> {
            // SAFETY: Suppresses Windows Error Reporting / crash dialog boxes in `plugin_host` so
            // access violations and aborts terminate immediately instead of stalling on WerFault.
            unsafe {
                SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
            }
            let canonical_path = canonicalize_plugin_path(dll_path)?;
            let callbacks = Box::new(HostCallbacks { on_send, on_log });
            let cb_ptr: *mut c_void = (&*callbacks as *const HostCallbacks) as *mut c_void;
            let host = BsHostV1 {
                abi_major: BS_ABI_MAJOR,
                abi_minor: BS_ABI_MINOR,
                struct_size: core::mem::size_of::<BsHostV1>() as u32,
                reserved: 0,
                ctx: cb_ptr,
                send: Some(trampoline_send),
                log: Some(trampoline_log),
            };

            let wide: Vec<u16> = canonical_path
                .as_os_str()
                .encode_wide()
                .chain(core::iter::once(0))
                .collect();

            let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
            // SAFETY: `wide` is a valid NUL-terminated UTF-16 canonical path string and `hFile` is null.
            let module = unsafe { LoadLibraryExW(wide.as_ptr(), core::ptr::null_mut(), flags) };
            if module == 0 {
                // SAFETY: `GetLastError` reads thread-local Win32 error state.
                let err = unsafe { GetLastError() };
                return Err(DllError::LoadFailed(err));
            }

            let sym_name = b"bs_plugin_entry\0";
            // SAFETY: `module` is a valid loaded HMODULE and `sym_name` is NUL-terminated ASCII.
            let raw_sym = unsafe { GetProcAddress(module, sym_name.as_ptr() as *const c_char) };
            if raw_sym.is_null() {
                // SAFETY: `module` is a valid loaded HMODULE being released on error.
                unsafe {
                    FreeLibrary(module);
                }
                return Err(DllError::SymbolMissing("bs_plugin_entry"));
            }

            // SAFETY: `raw_sym` was resolved for `"bs_plugin_entry"` whose C signature matches
            // `EntryFn` in `include/broadsword_plugin.h`.
            let entry: EntryFn = unsafe { core::mem::transmute(raw_sym) };
            let mut table = BsPluginV1::default();
            // SAFETY: `host` and `table` are initialized `#[repr(C)]` structs on this thread.
            let rc = unsafe { entry(&host as *const BsHostV1, &mut table as *mut BsPluginV1) };
            if rc != BS_OK {
                // SAFETY: `module` is a valid HMODULE being released after failed entry.
                unsafe {
                    FreeLibrary(module);
                }
                return Err(DllError::EntryError(rc));
            }

            let negotiated =
                match negotiate(AbiVersion::host_current(), AbiVersion::from_plugin(&table)) {
                    Ok(n) => n,
                    Err(e) => {
                        // SAFETY: `module` is a valid HMODULE being released after refused ABI.
                        unsafe {
                            FreeLibrary(module);
                        }
                        return Err(DllError::Abi(e));
                    }
                };

            Ok(Self {
                module,
                table,
                negotiated,
                _callbacks: callbacks,
            })
        }

        pub fn negotiated(&self) -> NegotiatedAbi {
            self.negotiated
        }

        pub fn describe(&self) -> Result<Vec<u8>, DllError> {
            let describe_fn = self
                .table
                .describe
                .ok_or(DllError::CallbackMissing("describe"))?;
            let mut buf = BsBuf::empty();
            let rc = describe_fn(self.table.ctx, &mut buf as *mut BsBuf);
            let bytes = self.take_buf(&mut buf);
            if rc != BS_OK {
                return Err(DllError::CallbackFailed {
                    name: "describe",
                    code: rc,
                });
            }
            Ok(bytes)
        }

        pub fn call(&self, req: &[u8]) -> Result<Vec<u8>, DllError> {
            let call_fn = self.table.call.ok_or(DllError::CallbackMissing("call"))?;
            let mut buf = BsBuf::empty();
            let rc = call_fn(
                self.table.ctx,
                req.as_ptr(),
                req.len(),
                &mut buf as *mut BsBuf,
            );
            let bytes = self.take_buf(&mut buf);
            if rc != BS_OK {
                return Err(DllError::CallbackFailed {
                    name: "call",
                    code: rc,
                });
            }
            Ok(bytes)
        }

        fn take_buf(&self, buf: &mut BsBuf) -> Vec<u8> {
            if buf.ptr.is_null() || buf.len == 0 {
                if let Some(free_fn) = self.table.free_buf
                    && !buf.ptr.is_null()
                {
                    free_fn(self.table.ctx, buf as *mut BsBuf);
                }
                return Vec::new();
            }
            // SAFETY: The plugin populated `buf.ptr` and `buf.len` for `buf.len` readable bytes
            // valid until `free_buf` is invoked below.
            let out = unsafe { core::slice::from_raw_parts(buf.ptr, buf.len) }.to_vec();
            if let Some(free_fn) = self.table.free_buf {
                free_fn(self.table.ctx, buf as *mut BsBuf);
            }
            out
        }
    }

    impl Drop for LoadedPlugin {
        fn drop(&mut self) {
            if let Some(shutdown_fn) = self.table.shutdown {
                shutdown_fn(self.table.ctx);
            }
            if self.module != 0 {
                // SAFETY: `self.module` is an active HMODULE acquired from `LoadLibraryExW`.
                unsafe {
                    FreeLibrary(self.module);
                }
                self.module = 0;
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::plugin_abi::{
        AbiVersion, BS_ABI_MAJOR, BS_ABI_MINOR, BS_ERR_INVALID_ARG, BS_OK, BsBuf, BsHostV1,
        BsPluginV1, negotiate,
    };
    use core::ffi::{CStr, c_char, c_int, c_void};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, PathBuf};

    type EntryFn = unsafe extern "C" fn(*const BsHostV1, *mut BsPluginV1) -> i32;

    const RTLD_NOW: c_int = 2;
    #[cfg(target_os = "macos")]
    const RTLD_LOCAL: c_int = 4;
    #[cfg(not(target_os = "macos"))]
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

    fn canonicalize_plugin_path(dll_path: &Path) -> Result<PathBuf, DllError> {
        if dll_path.as_os_str().is_empty() {
            return Err(DllError::InvalidPath("path must not be empty".to_string()));
        }
        if dll_path.as_os_str().as_bytes().contains(&0) {
            return Err(DllError::InvalidPath(
                "path contains interior NUL".to_string(),
            ));
        }
        if !dll_path.is_absolute() {
            return Err(DllError::InvalidPath(format!(
                "plugin path must be absolute: {}",
                dll_path.display()
            )));
        }
        if dll_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(DllError::InvalidPath(format!(
                "plugin path must be canonical without '..': {}",
                dll_path.display()
            )));
        }
        let canon = std::fs::canonicalize(dll_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DllError::FileNotFound(dll_path.display().to_string())
            } else {
                DllError::InvalidPath(format!("{}: {e}", dll_path.display()))
            }
        })?;
        if !canon.is_file() {
            return Err(DllError::InvalidPath(format!(
                "plugin path is not a regular file: {}",
                canon.display()
            )));
        }
        Ok(canon)
    }

    struct HostCallbacks {
        on_send: SafeSendFn,
        on_log: SafeLogFn,
    }

    extern "C" fn trampoline_send(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32 {
        if ctx.is_null() || (bytes.is_null() && len > 0) {
            return BS_ERR_INVALID_ARG;
        }
        // SAFETY: `ctx` points to a heap-allocated `HostCallbacks` owned by `LoadedPlugin`
        // for the entire lifetime of the loaded plugin.
        let cb = unsafe { &*(ctx as *const HostCallbacks) };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: Plugin C ABI contract requires `bytes` to be readable for `len` bytes
            // during synchronous `host.send(...)`.
            unsafe { core::slice::from_raw_parts(bytes, len) }
        };
        (cb.on_send)(slice)
    }

    extern "C" fn trampoline_log(ctx: *mut c_void, level: u32, msg: *const u8, len: usize) {
        if ctx.is_null() || (msg.is_null() && len > 0) {
            return;
        }
        // SAFETY: `ctx` points to `HostCallbacks` owned by `LoadedPlugin`.
        let cb = unsafe { &*(ctx as *const HostCallbacks) };
        let slice = if len == 0 {
            &[]
        } else {
            // SAFETY: Plugin C ABI contract requires `msg` to be readable for `len` bytes
            // during synchronous `host.log(...)`.
            unsafe { core::slice::from_raw_parts(msg, len) }
        };
        let text = String::from_utf8_lossy(slice);
        (cb.on_log)(level, &text);
    }

    pub struct LoadedPlugin {
        handle: *mut c_void,
        table: BsPluginV1,
        negotiated: NegotiatedAbi,
        _callbacks: Box<HostCallbacks>,
    }

    impl LoadedPlugin {
        pub fn load(
            dll_path: &Path,
            on_send: SafeSendFn,
            on_log: SafeLogFn,
        ) -> Result<Self, DllError> {
            let canonical_path = canonicalize_plugin_path(dll_path)?;
            let c_path = CString::new(canonical_path.as_os_str().as_bytes())
                .map_err(|_| DllError::InvalidPath("path contains interior NUL".to_string()))?;

            let callbacks = Box::new(HostCallbacks { on_send, on_log });
            let cb_ptr: *mut c_void = (&*callbacks as *const HostCallbacks) as *mut c_void;
            let host = BsHostV1 {
                abi_major: BS_ABI_MAJOR,
                abi_minor: BS_ABI_MINOR,
                struct_size: core::mem::size_of::<BsHostV1>() as u32,
                reserved: 0,
                ctx: cb_ptr,
                send: Some(trampoline_send),
                log: Some(trampoline_log),
            };

            // SAFETY: `c_path` is a valid NUL-terminated canonical filesystem path.
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            if handle.is_null() {
                return Err(DllError::LoadFailedMsg(last_dlerror(
                    "dlopen returned null",
                )));
            }

            let sym_name = c"bs_plugin_entry";
            // SAFETY: Clearing any stale thread-local `dlerror` state before `dlsym`.
            let _ = unsafe { dlerror() };
            // SAFETY: `handle` is a valid `dlopen` handle and `sym_name` is a NUL-terminated C string.
            let raw_sym = unsafe { dlsym(handle, sym_name.as_ptr()) };
            if raw_sym.is_null() {
                // SAFETY: `handle` is a valid `dlopen` handle being released on error.
                unsafe {
                    let _ = dlclose(handle);
                }
                return Err(DllError::SymbolMissing("bs_plugin_entry"));
            }

            // SAFETY: `raw_sym` was resolved for `"bs_plugin_entry"` whose C signature matches
            // `EntryFn` in `include/broadsword_plugin.h`.
            let entry: EntryFn = unsafe { core::mem::transmute::<*mut c_void, EntryFn>(raw_sym) };
            let mut table = BsPluginV1::default();
            // SAFETY: `host` and `table` are initialized `#[repr(C)]` structs on this thread.
            let rc = unsafe { entry(&host as *const BsHostV1, &mut table as *mut BsPluginV1) };
            if rc != BS_OK {
                // SAFETY: `handle` is a valid `dlopen` handle being released after failed entry.
                unsafe {
                    let _ = dlclose(handle);
                }
                return Err(DllError::EntryError(rc));
            }

            let negotiated =
                match negotiate(AbiVersion::host_current(), AbiVersion::from_plugin(&table)) {
                    Ok(n) => n,
                    Err(e) => {
                        // SAFETY: `handle` is a valid `dlopen` handle being released after refused ABI.
                        unsafe {
                            let _ = dlclose(handle);
                        }
                        return Err(DllError::Abi(e));
                    }
                };

            Ok(Self {
                handle,
                table,
                negotiated,
                _callbacks: callbacks,
            })
        }

        pub fn negotiated(&self) -> NegotiatedAbi {
            self.negotiated
        }

        pub fn describe(&self) -> Result<Vec<u8>, DllError> {
            let describe_fn = self
                .table
                .describe
                .ok_or(DllError::CallbackMissing("describe"))?;
            let mut buf = BsBuf::empty();
            let rc = describe_fn(self.table.ctx, &mut buf as *mut BsBuf);
            let bytes = self.take_buf(&mut buf);
            if rc != BS_OK {
                return Err(DllError::CallbackFailed {
                    name: "describe",
                    code: rc,
                });
            }
            Ok(bytes)
        }

        pub fn call(&self, req: &[u8]) -> Result<Vec<u8>, DllError> {
            let call_fn = self.table.call.ok_or(DllError::CallbackMissing("call"))?;
            let mut buf = BsBuf::empty();
            let rc = call_fn(
                self.table.ctx,
                req.as_ptr(),
                req.len(),
                &mut buf as *mut BsBuf,
            );
            let bytes = self.take_buf(&mut buf);
            if rc != BS_OK {
                return Err(DllError::CallbackFailed {
                    name: "call",
                    code: rc,
                });
            }
            Ok(bytes)
        }

        fn take_buf(&self, buf: &mut BsBuf) -> Vec<u8> {
            if buf.ptr.is_null() || buf.len == 0 {
                if let Some(free_fn) = self.table.free_buf
                    && !buf.ptr.is_null()
                {
                    free_fn(self.table.ctx, buf as *mut BsBuf);
                }
                return Vec::new();
            }
            // SAFETY: The plugin populated `buf.ptr` and `buf.len` for `buf.len` readable bytes
            // valid until `free_buf` is invoked below.
            let out = unsafe { core::slice::from_raw_parts(buf.ptr, buf.len) }.to_vec();
            if let Some(free_fn) = self.table.free_buf {
                free_fn(self.table.ctx, buf as *mut BsBuf);
            }
            out
        }
    }

    impl Drop for LoadedPlugin {
        fn drop(&mut self) {
            if let Some(shutdown_fn) = self.table.shutdown {
                shutdown_fn(self.table.ctx);
            }
            if !self.handle.is_null() {
                // SAFETY: `self.handle` is an active handle acquired from `dlopen`.
                unsafe {
                    let _ = dlclose(self.handle);
                }
                self.handle = core::ptr::null_mut();
            }
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    pub struct LoadedPlugin;

    impl LoadedPlugin {
        pub fn load(
            _dll_path: &Path,
            _on_send: SafeSendFn,
            _on_log: SafeLogFn,
        ) -> Result<Self, DllError> {
            Err(DllError::UnsupportedPlatform)
        }
        pub fn negotiated(&self) -> NegotiatedAbi {
            unreachable!()
        }
        pub fn describe(&self) -> Result<Vec<u8>, DllError> {
            Err(DllError::UnsupportedPlatform)
        }
        pub fn call(&self, _req: &[u8]) -> Result<Vec<u8>, DllError> {
            Err(DllError::UnsupportedPlatform)
        }
    }
}

pub use imp::LoadedPlugin;

#[cfg(all(test, any(windows, unix)))]
mod tests {
    use super::*;

    fn noop_send(_: &[u8]) -> i32 {
        0
    }
    fn noop_log(_: u32, _: &str) {}

    #[test]
    fn load_rejects_relative_bare_and_traversal_paths() {
        assert!(matches!(
            LoadedPlugin::load(Path::new(""), noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        assert!(matches!(
            LoadedPlugin::load(Path::new("kernel32.dll"), noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        assert!(matches!(
            LoadedPlugin::load(Path::new("libc.so.6"), noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        assert!(matches!(
            LoadedPlugin::load(Path::new("./relative_plugin.dll"), noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        assert!(matches!(
            LoadedPlugin::load(Path::new("./relative_plugin.so"), noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        let traversal = std::env::temp_dir().join("..").join("missing_plugin.dll");
        assert!(matches!(
            LoadedPlugin::load(&traversal, noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        let traversal_so = std::env::temp_dir().join("..").join("missing_plugin.so");
        assert!(matches!(
            LoadedPlugin::load(&traversal_so, noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        let dir = std::env::temp_dir();
        assert!(matches!(
            LoadedPlugin::load(&dir, noop_send, noop_log),
            Err(DllError::InvalidPath(_))
        ));
        let missing = std::env::temp_dir().join("definitely_absent_bs_plugin_12345.dll");
        assert!(matches!(
            LoadedPlugin::load(&missing, noop_send, noop_log),
            Err(DllError::FileNotFound(_))
        ));
        let missing_so = std::env::temp_dir().join("definitely_absent_bs_plugin_12345.so");
        assert!(matches!(
            LoadedPlugin::load(&missing_so, noop_send, noop_log),
            Err(DllError::FileNotFound(_))
        ));
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let with_nul = Path::new(OsStr::from_bytes(b"/tmp/bad\0plugin.so"));
            assert!(matches!(
                LoadedPlugin::load(with_nul, noop_send, noop_log),
                Err(DllError::InvalidPath(_))
            ));
        }
    }
}
