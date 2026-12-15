//! Versioned C ABI plugin host with shadow-copy hot reload (Windows and Unix; Unsupported stub elsewhere).

use core::ffi::c_void;
use core::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const PLUGIN_ABI_VERSION: u32 = 1;

#[cfg(windows)]
pub const ALLOWED_TEST_PLUGINS: &[&str] = &["plugin_v1.dll", "plugin_v2.dll", "plugin_bad_abi.dll"];
#[cfg(target_os = "macos")]
pub const ALLOWED_TEST_PLUGINS: &[&str] = &[
    "libplugin_v1.dylib",
    "libplugin_v2.dylib",
    "libplugin_bad_abi.dylib",
];
#[cfg(all(unix, not(target_os = "macos")))]
pub const ALLOWED_TEST_PLUGINS: &[&str] = &[
    "libplugin_v1.so",
    "libplugin_v2.so",
    "libplugin_bad_abi.so",
];
#[cfg(not(any(windows, unix)))]
pub const ALLOWED_TEST_PLUGINS: &[&str] = &[];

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
    MissingState { expected_bytes: usize },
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
            Self::MissingState { expected_bytes } => {
                write!(f, "plugin returned null for {expected_bytes} bytes of saved state")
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
    let ok = ALLOWED_TEST_PLUGINS.iter().any(|allowed| {
        #[cfg(windows)]
        {
            allowed.eq_ignore_ascii_case(name)
        }
        #[cfg(not(windows))]
        {
            *allowed == name
        }
    });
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
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

fn read_stamp(path: &Path) -> Result<FileStamp, PluginError> {
    let meta = std::fs::metadata(path).map_err(|e| PluginError::Io(e.to_string()))?;
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    })
}

#[cfg(any(windows, unix))]
mod platform {
    use super::*;
    use crate::dynlib::{DynLib, DynLibError};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SHADOW_COUNTER: AtomicU64 = AtomicU64::new(1);

    pub struct LoadedLib {
        lib: Option<DynLib>,
        #[cfg(windows)]
        shadow_path: PathBuf,
        vtable: *const PluginVTable,
    }

    #[cfg(windows)]
    fn open_shadow_lib(source_path: &Path, file_name: &str) -> Result<(DynLib, PathBuf), PluginError> {
        let id = SHADOW_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_root = std::env::temp_dir();
        let temp_abs = if temp_root.is_absolute() {
            temp_root
        } else {
            std::path::absolute(&temp_root).map_err(|e| PluginError::Io(e.to_string()))?
        };
        let shadow_path = temp_abs.join(format!(
            "bs_plugin_{}_{}_{}",
            std::process::id(),
            id,
            file_name
        ));
        std::fs::copy(source_path, &shadow_path).map_err(|e| PluginError::Io(e.to_string()))?;

        let lib = DynLib::open_path(&shadow_path).map_err(|e| {
            let _ = std::fs::remove_file(&shadow_path);
            PluginError::LoadFailed(e.to_string())
        })?;
        Ok((lib, shadow_path))
    }

    #[cfg(unix)]
    const MAX_SHADOW_ALLOC_ATTEMPTS: usize = 16;

    #[cfg(unix)]
    fn random_hex_128(id: u64) -> String {
        use core::fmt::Write as _;
        use std::io::Read;

        let mut bytes = [0u8; 16];
        let ok = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .is_ok();
        if !ok {
            use std::collections::hash_map::RandomState;
            use std::hash::{BuildHasher, Hasher};

            let mut h1 = RandomState::new().build_hasher();
            h1.write_u32(std::process::id());
            h1.write_u64(id);
            let mut h2 = RandomState::new().build_hasher();
            h2.write_u64(id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            bytes[..8].copy_from_slice(&h1.finish().to_le_bytes());
            bytes[8..].copy_from_slice(&h2.finish().to_le_bytes());
        }
        let mut hex = String::with_capacity(32);
        for b in bytes {
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    #[cfg(unix)]
    pub(super) fn create_unix_shadow_file(
        source_path: &Path,
        shadow_path: &Path,
    ) -> std::io::Result<()> {
        use std::fs::{File, OpenOptions};
        use std::os::unix::fs::OpenOptionsExt;

        let mut src = File::open(source_path)?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(shadow_path)?;
        if let Err(e) = std::io::copy(&mut src, &mut dst) {
            drop(dst);
            let _ = std::fs::remove_file(shadow_path);
            return Err(e);
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(super) fn create_unix_shadow_in_dir(
        shadow_dir: &Path,
        source_path: &Path,
        file_name: &str,
    ) -> std::io::Result<PathBuf> {
        use std::fs::DirBuilder;
        use std::os::unix::fs::DirBuilderExt;

        // `mkdir(2)` fails atomically with `AlreadyExists` on any pre-existing file,
        // directory, or symlink, and `0o700` keeps the directory private to our UID.
        DirBuilder::new().mode(0o700).create(shadow_dir)?;

        let shadow_path = shadow_dir.join(file_name);
        if let Err(e) = create_unix_shadow_file(source_path, &shadow_path) {
            let _ = std::fs::remove_dir(shadow_dir);
            return Err(e);
        }
        Ok(shadow_path)
    }

    #[cfg(unix)]
    fn open_shadow_lib(source_path: &Path, file_name: &str) -> Result<DynLib, PluginError> {
        let temp_root = std::env::temp_dir();
        let temp_abs = std::fs::canonicalize(&temp_root)
            .or_else(|_| {
                if temp_root.is_absolute() {
                    Ok(temp_root)
                } else {
                    std::path::absolute(&temp_root)
                }
            })
            .map_err(|e| PluginError::Io(e.to_string()))?;

        let mut allocated = None;
        for _ in 0..MAX_SHADOW_ALLOC_ATTEMPTS {
            let id = SHADOW_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nonce = random_hex_128(id);
            let shadow_dir = temp_abs.join(format!(
                "bs_plugin_{}_{}_{}",
                std::process::id(),
                id,
                nonce
            ));
            match create_unix_shadow_in_dir(&shadow_dir, source_path, file_name) {
                Ok(shadow_path) => {
                    allocated = Some((shadow_dir, shadow_path));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(PluginError::Io(e.to_string())),
            }
        }
        let (shadow_dir, shadow_path) = allocated.ok_or_else(|| {
            PluginError::Io("failed to create exclusive shadow directory".to_string())
        })?;

        // On Unix, once `dlopen` maps the shared object, the kernel keeps the inode
        // alive until `dlclose`. Unlink the shadow file and its private directory
        // immediately on both success and failure so nothing lingers in `/tmp`.
        let open_res = DynLib::open_path(&shadow_path);
        let _ = std::fs::remove_file(&shadow_path);
        let _ = std::fs::remove_dir(&shadow_dir);
        open_res.map_err(|e| PluginError::LoadFailed(e.to_string()))
    }

    impl LoadedLib {
        pub fn open_shadow(source_path: &Path, file_name: &str) -> Result<Self, PluginError> {
            #[cfg(windows)]
            let (lib, shadow_path) = open_shadow_lib(source_path, file_name)?;
            #[cfg(unix)]
            let lib = open_shadow_lib(source_path, file_name)?;

            let cleanup = |lib: DynLib| {
                drop(lib);
                #[cfg(windows)]
                {
                    let _ = std::fs::remove_file(&shadow_path);
                }
            };

            // SAFETY: The trusted fixture exports this C signature. The returned
            // table is valid only while the library is loaded.
            let get_vtable: extern "C" fn() -> *const PluginVTable =
                match unsafe { lib.symbol(c"broadsword_plugin_vtable") } {
                    Ok(f) => f,
                    Err(DynLibError::SymbolNotFound { .. }) => {
                        cleanup(lib);
                        return Err(PluginError::MissingSymbol("broadsword_plugin_vtable"));
                    }
                    Err(e) => {
                        cleanup(lib);
                        return Err(PluginError::LoadFailed(e.to_string()));
                    }
                };
            let vt_ptr = get_vtable();
            if vt_ptr.is_null() {
                cleanup(lib);
                return Err(PluginError::MissingSymbol("broadsword_plugin_vtable (null)"));
            }
            // SAFETY: All versions start with a readable u32 version field.
            // An incompatible table need not have the rest of the v1 layout.
            let found = unsafe { vt_ptr.cast::<u32>().read_unaligned() };
            if found != PLUGIN_ABI_VERSION {
                cleanup(lib);
                return Err(PluginError::AbiMismatch {
                    expected: PLUGIN_ABI_VERSION,
                    found,
                });
            }

            Ok(Self {
                lib: Some(lib),
                #[cfg(windows)]
                shadow_path,
                vtable: vt_ptr,
            })
        }

        pub fn vtable(&self) -> &PluginVTable {
            // SAFETY: The accepted ABI supplies a complete immutable v1 table.
            // This borrow of its owner keeps the library loaded for the entire call.
            unsafe { &*self.vtable }
        }
    }

    impl Drop for LoadedLib {
        fn drop(&mut self) {
            // Drop `DynLib` first so `FreeLibrary`/`dlclose` completes before removing the shadow file.
            self.lib.take();
            #[cfg(windows)]
            {
                let _ = std::fs::remove_file(&self.shadow_path);
            }
        }
    }
}

#[cfg(not(any(windows, unix)))]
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
        if state_ptr.is_null() && state_len != 0 {
            return Err(PluginError::MissingState { expected_bytes: state_len });
        }
        let state_bytes = if !state_ptr.is_null() && state_len > 0 {
            // SAFETY: Plugin `save_state` returned non-null `state_ptr` valid for `state_len` bytes until `free_buf` is called below.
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

#[cfg(all(test, unix))]
mod tests {
    use super::platform::{create_unix_shadow_file, create_unix_shadow_in_dir};
    use std::io::ErrorKind;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "foundation_plugin_unit_{tag}_{}_{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unix_shadow_refuses_preplanted_symlink_dir() {
        let tmp = TempDir::new("symlink_dir");
        let src = tmp.0.join("src.so");
        std::fs::write(&src, b"PLUGIN_BYTES").unwrap();

        let victim_dir = tmp.0.join("victim_dir");
        std::fs::create_dir(&victim_dir).unwrap();
        let sentinel = victim_dir.join("sentinel.txt");
        std::fs::write(&sentinel, b"KEEP_ME").unwrap();

        let planted_dir = tmp.0.join("shadow_dir");
        symlink(&victim_dir, &planted_dir).unwrap();

        let err = create_unix_shadow_in_dir(&planted_dir, &src, "libplugin_v1.so").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert!(std::fs::symlink_metadata(&planted_dir)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!victim_dir.join("libplugin_v1.so").exists());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"KEEP_ME");
    }

    #[test]
    fn unix_shadow_refuses_preplanted_symlink_and_regular_file() {
        let tmp = TempDir::new("symlink_file");
        let src = tmp.0.join("src.so");
        std::fs::write(&src, b"PLUGIN_BYTES").unwrap();

        let victim = tmp.0.join("victim.bin");
        std::fs::write(&victim, b"VICTIM_BYTES").unwrap();
        let planted_link = tmp.0.join("link.so");
        symlink(&victim, &planted_link).unwrap();

        let err = create_unix_shadow_file(&src, &planted_link).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&victim).unwrap(), b"VICTIM_BYTES");
        assert!(std::fs::symlink_metadata(&planted_link)
            .unwrap()
            .file_type()
            .is_symlink());

        let planted_file = tmp.0.join("existing.so");
        std::fs::write(&planted_file, b"EXISTING_BYTES").unwrap();
        let err = create_unix_shadow_file(&src, &planted_file).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&planted_file).unwrap(), b"EXISTING_BYTES");
    }

    #[test]
    fn unix_shadow_creates_private_0700_dir_and_file() {
        let tmp = TempDir::new("private_mode");
        let src = tmp.0.join("src.so");
        std::fs::write(&src, b"PLUGIN_BYTES").unwrap();

        let shadow_dir = tmp.0.join("fresh_shadow_dir");
        let shadow_path = create_unix_shadow_in_dir(&shadow_dir, &src, "libplugin_v1.so").unwrap();

        let dir_mode = std::fs::symlink_metadata(&shadow_dir).unwrap().mode() & 0o777;
        let file_mode = std::fs::symlink_metadata(&shadow_path).unwrap().mode() & 0o777;
        assert_eq!(dir_mode & 0o077, 0, "shadow dir must have no group/other bits: {dir_mode:o}");
        assert_eq!(dir_mode & 0o700, 0o700, "shadow dir must be owner rwx: {dir_mode:o}");
        assert_eq!(file_mode & 0o077, 0, "shadow file must have no group/other bits: {file_mode:o}");
        assert_eq!(file_mode & 0o700, 0o700, "shadow file must be owner rwx: {file_mode:o}");
        assert_eq!(std::fs::read(&shadow_path).unwrap(), b"PLUGIN_BYTES");
    }

    #[test]
    fn unix_shadow_missing_source_cleans_up_empty_dir() {
        let tmp = TempDir::new("missing_src");
        let shadow_dir = tmp.0.join("empty_shadow_dir");
        let missing = tmp.0.join("does_not_exist.so");

        let err = create_unix_shadow_in_dir(&shadow_dir, &missing, "libplugin_v1.so").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(!shadow_dir.exists());
    }
}
