//! Versioned C ABI plugin host with shadow-copy hot reload (Windows; Unsupported stub elsewhere).

use core::ffi::c_void;
use core::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

pub const PLUGIN_ABI_VERSION: u32 = 1;
pub const ALLOWED_TEST_PLUGINS: &[&str] = &["plugin_v1.dll", "plugin_v2.dll", "plugin_bad_abi.dll"];

static SHADOW_COUNTER: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
pub struct PluginVTable {
    pub abi_version: u32,
    pub init: extern "C" fn(state_ptr: *const u8, state_len: usize) -> *mut c_void,
    pub shutdown: extern "C" fn(ctx: *mut c_void),
    pub save_state: extern "C" fn(ctx: *mut c_void, out_len: *mut usize) -> *mut u8,
    pub free_buf: extern "C" fn(ptr: *mut u8, len: usize),
    pub invoke: extern "C" fn(ctx: *mut c_void, arg: i32) -> i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    Unsupported,
    NotAllowed(String),
    Io(String),
    LoadFailed(String),
    MissingSymbol(&'static str),
    AbiMismatch { expected: u32, found: u32 },
    InitFailed,
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "plugin loading is unsupported on this platform"),
            Self::NotAllowed(name) => write!(f, "plugin '{name}' is not in the allow-list"),
            Self::Io(msg) => write!(f, "plugin I/O error: {msg}"),
            Self::LoadFailed(msg) => write!(f, "failed to load plugin library: {msg}"),
            Self::MissingSymbol(sym) => write!(f, "missing required symbol '{sym}'"),
            Self::AbiMismatch { expected, found } => {
                write!(f, "plugin ABI mismatch: expected v{expected}, found v{found}")
            }
            Self::InitFailed => write!(f, "plugin init returned null"),
        }
    }
}

impl std::error::Error for PluginError {}

fn check_allowed(path: &Path) -> Result<String, PluginError> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| PluginError::NotAllowed(path.display().to_string()))?;
    let ok = ALLOWED_TEST_PLUGINS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(name));
    if ok {
        Ok(name.to_string())
    } else {
        Err(PluginError::NotAllowed(name.to_string()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn read_stamp(path: &Path) -> Result<FileStamp, PluginError> {
    let meta = std::fs::metadata(path).map_err(|e| PluginError::Io(e.to_string()))?;
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

#[cfg(windows)]
mod platform {
    use super::*;

    type HModule = *mut c_void;
    type FarProc = *const c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> HModule;
        fn GetProcAddress(hModule: HModule, lpProcName: *const u8) -> FarProc;
        fn FreeLibrary(hLibModule: HModule) -> i32;
        fn GetLastError() -> u32;
    }

    pub struct LoadedLib {
        handle: HModule,
        shadow_path: PathBuf,
        vtable: &'static PluginVTable,
    }

    impl LoadedLib {
        pub fn open_shadow(source_path: &Path, file_name: &str) -> Result<Self, PluginError> {
            let id = SHADOW_COUNTER.fetch_add(1, Ordering::Relaxed);
            let shadow_path = std::env::temp_dir().join(format!(
                "bs_plugin_{}_{}_{}",
                std::process::id(),
                id,
                file_name
            ));
            std::fs::copy(source_path, &shadow_path).map_err(|e| PluginError::Io(e.to_string()))?;

            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = shadow_path
                .as_os_str()
                .encode_wide()
                .chain(core::iter::once(0))
                .collect();
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                let err = unsafe { GetLastError() };
                let _ = std::fs::remove_file(&shadow_path);
                return Err(PluginError::LoadFailed(format!("LoadLibraryW error {err}")));
            }

            let sym = b"broadsword_plugin_vtable\0";
            let proc_addr = unsafe { GetProcAddress(handle, sym.as_ptr()) };
            if proc_addr.is_null() {
                unsafe {
                    FreeLibrary(handle);
                }
                let _ = std::fs::remove_file(&shadow_path);
                return Err(PluginError::MissingSymbol("broadsword_plugin_vtable"));
            }

            let get_vtable: extern "C" fn() -> *const PluginVTable =
                unsafe { core::mem::transmute(proc_addr) };
            let vt_ptr = get_vtable();
            if vt_ptr.is_null() {
                unsafe {
                    FreeLibrary(handle);
                }
                let _ = std::fs::remove_file(&shadow_path);
                return Err(PluginError::MissingSymbol("broadsword_plugin_vtable (null)"));
            }
            let vtable: &'static PluginVTable = unsafe { &*vt_ptr };
            if vtable.abi_version != PLUGIN_ABI_VERSION {
                let found = vtable.abi_version;
                unsafe {
                    FreeLibrary(handle);
                }
                let _ = std::fs::remove_file(&shadow_path);
                return Err(PluginError::AbiMismatch {
                    expected: PLUGIN_ABI_VERSION,
                    found,
                });
            }

            Ok(Self {
                handle,
                shadow_path,
                vtable,
            })
        }

        pub fn vtable(&self) -> &'static PluginVTable {
            self.vtable
        }
    }

    impl Drop for LoadedLib {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    FreeLibrary(self.handle);
                }
                self.handle = core::ptr::null_mut();
            }
            let _ = std::fs::remove_file(&self.shadow_path);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub struct LoadedLib {
        vtable: &'static PluginVTable,
    }

    impl LoadedLib {
        pub fn open_shadow(_source_path: &Path, _file_name: &str) -> Result<Self, PluginError> {
            Err(PluginError::Unsupported)
        }

        pub fn vtable(&self) -> &'static PluginVTable {
            self.vtable
        }
    }
}

pub struct HotPlugin {
    source_path: PathBuf,
    stamp: FileStamp,
    lib: platform::LoadedLib,
    ctx: *mut c_void,
}

impl HotPlugin {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, PluginError> {
        let source_path = path.as_ref().to_path_buf();
        let file_name = check_allowed(&source_path)?;
        let stamp = read_stamp(&source_path)?;
        let lib = platform::LoadedLib::open_shadow(&source_path, &file_name)?;
        let ctx = (lib.vtable().init)(core::ptr::null(), 0);
        if ctx.is_null() {
            return Err(PluginError::InitFailed);
        }
        Ok(Self {
            source_path,
            stamp,
            lib,
            ctx,
        })
    }

    pub fn invoke(&self, arg: i32) -> i32 {
        (self.lib.vtable().invoke)(self.ctx, arg)
    }

    pub fn reload_if_changed(&mut self) -> Result<bool, PluginError> {
        let new_stamp = read_stamp(&self.source_path)?;
        if new_stamp == self.stamp {
            return Ok(false);
        }
        self.reload_now(new_stamp)?;
        Ok(true)
    }

    pub fn force_reload(&mut self) -> Result<(), PluginError> {
        let new_stamp = read_stamp(&self.source_path)?;
        self.reload_now(new_stamp)
    }

    fn reload_now(&mut self, new_stamp: FileStamp) -> Result<(), PluginError> {
        let file_name = check_allowed(&self.source_path)?;
        let new_lib = platform::LoadedLib::open_shadow(&self.source_path, &file_name)?;

        // Export state from old plugin before initializing new one.
        let mut state_len = 0usize;
        let state_ptr = (self.lib.vtable().save_state)(self.ctx, &mut state_len);
        let state_bytes = if !state_ptr.is_null() && state_len > 0 {
            let slice = unsafe { core::slice::from_raw_parts(state_ptr, state_len) };
            let copied = slice.to_vec();
            (self.lib.vtable().free_buf)(state_ptr, state_len);
            copied
        } else {
            if !state_ptr.is_null() {
                (self.lib.vtable().free_buf)(state_ptr, state_len);
            }
            Vec::new()
        };

        let new_ctx = (new_lib.vtable().init)(
            if state_bytes.is_empty() {
                core::ptr::null()
            } else {
                state_bytes.as_ptr()
            },
            state_bytes.len(),
        );
        if new_ctx.is_null() {
            // Keep old plugin running if new init fails.
            return Err(PluginError::InitFailed);
        }

        // Shutdown and replace old plugin.
        (self.lib.vtable().shutdown)(self.ctx);
        self.ctx = new_ctx;
        self.lib = new_lib;
        self.stamp = new_stamp;
        Ok(())
    }
}

impl Drop for HotPlugin {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            (self.lib.vtable().shutdown)(self.ctx);
            self.ctx = core::ptr::null_mut();
        }
    }
}
