//! Windows DLL loader (`LoadLibraryW`, `GetProcAddress`, `FreeLibrary`) for `plugin_host`.

use crate::plugin_abi::{
    AbiError, AbiVersion, BsBuf, BsHostV1, BsPluginV1, NegotiatedAbi, BS_ABI_MAJOR, BS_ABI_MINOR,
    BS_ERR_INVALID_ARG, BS_OK,
};
use core::ffi::c_void;
use core::fmt;
use std::path::Path;

pub type SafeSendFn = fn(&[u8]) -> i32;
pub type SafeLogFn = fn(u32, &str);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DllError {
    UnsupportedPlatform,
    FileNotFound(String),
    LoadFailed(u32),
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
            Self::FileNotFound(p) => write!(f, "plugin DLL not found: {p}"),
            Self::LoadFailed(err) => write!(f, "LoadLibraryW failed with Win32 error {err}"),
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
    use crate::plugin_abi::negotiate;
    use core::ffi::c_char;
    use std::os::windows::ffi::OsStrExt;

    type Hmodule = isize;
    type EntryFn = unsafe extern "C" fn(*const BsHostV1, *mut BsPluginV1) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> Hmodule;
        fn GetProcAddress(hModule: Hmodule, lpProcName: *const c_char) -> *const c_void;
        fn FreeLibrary(hModule: Hmodule) -> i32;
        fn GetLastError() -> u32;
        fn SetErrorMode(uMode: u32) -> u32;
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
            if !dll_path.exists() {
                return Err(DllError::FileNotFound(dll_path.display().to_string()));
            }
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

            let wide: Vec<u16> = dll_path
                .as_os_str()
                .encode_wide()
                .chain(core::iter::once(0))
                .collect();

            // SAFETY: `wide` is a valid NUL-terminated UTF-16 path string.
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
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
                if let Some(free_fn) = self.table.free_buf {
                    if !buf.ptr.is_null() {
                        free_fn(self.table.ctx, buf as *mut BsBuf);
                    }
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
                // SAFETY: `self.module` is an active HMODULE acquired from `LoadLibraryW`.
                unsafe {
                    FreeLibrary(self.module);
                }
                self.module = 0;
            }
        }
    }
}

#[cfg(not(windows))]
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
