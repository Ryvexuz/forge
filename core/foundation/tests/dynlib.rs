use foundation::dynlib::{DynLib, DynLibError};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "foundation_dynlib_test_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn compile_test_cdylib(dir: &Path, name: &str) -> (PathBuf, String) {
    let src = dir.join(format!("{name}.rs"));
    fs::write(
        &src,
        r#"
#[no_mangle]
pub extern "C" fn broadsword_dynlib_add(a: i32, b: i32) -> i32 {
    a.wrapping_add(b)
}
"#,
    )
    .unwrap();

    let filename = if cfg!(windows) {
        format!("{name}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{name}.dylib")
    } else {
        format!("lib{name}.so")
    };
    let out = dir.join(&filename);
    let status = Command::new("rustc")
        .args(["--edition", "2021", "--crate-type", "cdylib"])
        .arg(&src)
        .arg("-o")
        .arg(&out)
        .status()
        .expect("failed to invoke rustc");
    assert!(status.success(), "rustc failed building {}", out.display());
    (out, filename)
}

#[cfg(windows)]
fn system_library_dir_and_name() -> (PathBuf, &'static str) {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    (root.join("System32"), "kernel32.dll")
}

#[cfg(unix)]
fn unix_libc_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["libSystem.B.dylib"]
    }
    #[cfg(not(target_os = "macos"))]
    {
        &["libc.so.6", "libc.so"]
    }
}

#[cfg(unix)]
fn open_system_libc() -> DynLib {
    let candidates = unix_libc_candidates();
    for candidate in candidates {
        if let Ok(lib) = DynLib::open_system_library(candidate) {
            return lib;
        }
    }
    panic!("failed to open system libc from candidates: {candidates:?}");
}

#[test]
fn dynlib_missing_invalid_and_corrupt_paths() {
    let tmp = TempDir::new("errors");

    assert!(matches!(
        DynLib::open_path(Path::new("")),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_path(tmp.path()),
        Err(DynLibError::InvalidPath { .. })
    ));

    let missing = tmp.path().join("nonexistent_library.dll");
    assert!(matches!(
        DynLib::open_path(&missing),
        Err(DynLibError::MissingFile { path }) if path == missing
    ));
    assert!(matches!(
        DynLib::open_path(Path::new("./definitely_missing_rel_lib.dll")),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_path(Path::new("kernel32.dll")),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_path(&tmp.path().join("..").join("missing.dll")),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_in_dir(Path::new("relative_dir"), "foo.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), "../escape.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_system_library("untrusted_custom.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_system_library("sub/kernel32.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));

    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), "missing.dll"),
        Err(DynLibError::MissingFile { .. })
    ));
    assert!(matches!(
        DynLib::open_in_dir(Path::new(""), "foo.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), ""),
        Err(DynLibError::InvalidPath { .. })
    ));
    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), "bad\0name.dll"),
        Err(DynLibError::InvalidPath { .. })
    ));
    let abs_file = tmp.path().join("abs.dll");
    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), abs_file.to_str().unwrap()),
        Err(DynLibError::InvalidPath { .. })
    ));

    // Existing non-library file fails inside the OS loader with LoadFailed.
    let garbage = tmp.path().join("not_a_dll.dll");
    fs::write(&garbage, b"this is not a valid shared library").unwrap();
    assert!(matches!(
        DynLib::open_in_dir(tmp.path(), "not_a_dll.dll"),
        Err(DynLibError::LoadFailed { .. })
    ));
}

#[test]
fn dynlib_system_library_symbols_errors_threads_and_leak() {
    #[cfg(windows)]
    {
        let (sys32, dll_name) = system_library_dir_and_name();

        // 1. Bare names are refused by open_path, while allow-listed OS libraries use open_system_library.
        assert!(matches!(
            DynLib::open_path(Path::new(dll_name)),
            Err(DynLibError::InvalidPath { .. })
        ));
        let sys_lib = DynLib::open_system_library(dll_name).unwrap();
        // SAFETY: `raw_handle` is only checked for nullness while `sys_lib` is alive.
        assert!(unsafe { !sys_lib.raw_handle().is_null() });

        // 2. Open via open_in_dir (LoadLibraryExW with DLL_LOAD_DIR | DEFAULT_DIRS).
        let by_dir = DynLib::open_in_dir(&sys32, dll_name).unwrap();
        let get_pid: unsafe extern "system" fn() -> u32 =
            // SAFETY: `GetCurrentProcessId` in kernel32.dll matches `unsafe extern "system" fn() -> u32`.
            unsafe { by_dir.symbol(c"GetCurrentProcessId") }.unwrap();
        // SAFETY: `get_pid` is a valid kernel32 entry point with no preconditions.
        assert_eq!(unsafe { get_pid() }, std::process::id());

        // 3. Canonicalized \\?\ path is normalized cleanly.
        let canon = fs::canonicalize(sys32.join(dll_name)).unwrap();
        let from_canon = DynLib::open_path(&canon).unwrap();
        assert!(!from_canon.path().to_string_lossy().starts_with(r"\\?\"));

        // 4. Symbol error cases (missing symbol, empty CStr, interior NUL, wrong type size).
        assert!(matches!(
            // SAFETY: Symbol lookup tests non-existent symbol error path without calling it.
            unsafe { by_dir.symbol::<unsafe extern "system" fn() -> u32>(c"NonExistentBroadswordSym") },
            Err(DynLibError::SymbolNotFound { symbol, .. }) if symbol == "NonExistentBroadswordSym"
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests empty symbol validation without dereferencing.
            unsafe { by_dir.symbol::<unsafe extern "system" fn() -> u32>(c"") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests empty string validation without dereferencing.
            unsafe { by_dir.symbol_str::<unsafe extern "system" fn() -> u32>("") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests interior-NUL validation without dereferencing.
            unsafe {
                by_dir.symbol_str::<unsafe extern "system" fn() -> u32>("GetCurrent\0ProcessId")
            },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests type-size mismatch validation without dereferencing.
            unsafe { by_dir.symbol::<u32>(c"GetCurrentProcessId") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));

        // 5. Concurrent symbol lookup across threads (`Send + Sync`).
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let f: unsafe extern "system" fn() -> u32 =
                        // SAFETY: `by_dir` stays alive across scoped threads and `GetCurrentProcessId` matches signature.
                        unsafe { by_dir.symbol(c"GetCurrentProcessId") }.unwrap();
                    // SAFETY: Calling `GetCurrentProcessId` is thread-safe and has no preconditions.
                    assert_eq!(unsafe { f() }, std::process::id());
                });
            }
        });

        // 6. `leak()` keeps handle resident for `OnceLock` without double-free.
        static LEAKED: OnceLock<&'static DynLib> = OnceLock::new();
        let leaked = *LEAKED.get_or_init(|| sys_lib.leak());
        let f: unsafe extern "system" fn() -> u32 =
            // SAFETY: `leaked` is permanently resident and `GetCurrentProcessId` matches signature.
            unsafe { leaked.symbol(c"GetCurrentProcessId") }.unwrap();
        // SAFETY: Calling `GetCurrentProcessId` has no preconditions.
        assert_eq!(unsafe { f() }, std::process::id());
    }

    #[cfg(unix)]
    {
        // Bare names are refused by open_path, while allow-listed OS libraries use open_system_library.
        for candidate in unix_libc_candidates() {
            assert!(matches!(
                DynLib::open_path(Path::new(candidate)),
                Err(DynLibError::InvalidPath { .. })
            ));
        }
        assert!(matches!(
            DynLib::open_system_library("untrusted_custom.so"),
            Err(DynLibError::InvalidPath { .. })
        ));

        let libc = open_system_libc();
        // SAFETY: `raw_handle` is only checked for nullness while `libc` is alive.
        assert!(unsafe { !libc.raw_handle().is_null() });

        // SAFETY: `getpid` in libc matches `unsafe extern "C" fn() -> i32`.
        let getpid: unsafe extern "C" fn() -> i32 = unsafe { libc.symbol(c"getpid") }.unwrap();
        // SAFETY: `getpid` is async-signal-safe and has no preconditions.
        assert_eq!(unsafe { getpid() }, std::process::id() as i32);

        assert!(matches!(
            // SAFETY: Symbol lookup tests non-existent symbol error path without calling it.
            unsafe { libc.symbol::<unsafe extern "C" fn() -> i32>(c"NonExistentBroadswordSym") },
            Err(DynLibError::SymbolNotFound { symbol, .. }) if symbol == "NonExistentBroadswordSym"
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests empty symbol validation without dereferencing.
            unsafe { libc.symbol::<unsafe extern "C" fn() -> i32>(c"") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests empty string validation without dereferencing.
            unsafe { libc.symbol_str::<unsafe extern "C" fn() -> i32>("") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests interior-NUL validation without dereferencing.
            unsafe { libc.symbol_str::<unsafe extern "C" fn() -> i32>("get\0pid") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));
        assert!(matches!(
            // SAFETY: Symbol lookup tests type-size mismatch validation without dereferencing.
            unsafe { libc.symbol::<u32>(c"getpid") },
            Err(DynLibError::InvalidSymbolName { .. })
        ));

        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let f: unsafe extern "C" fn() -> i32 =
                        // SAFETY: `libc` stays alive across scoped threads and `getpid` matches signature.
                        unsafe { libc.symbol(c"getpid") }.unwrap();
                    // SAFETY: Calling `getpid` is thread-safe and has no preconditions.
                    assert_eq!(unsafe { f() }, std::process::id() as i32);
                });
            }
        });

        static LEAKED: OnceLock<&'static DynLib> = OnceLock::new();
        let leaked = *LEAKED.get_or_init(|| libc.leak());
        // SAFETY: `leaked` is permanently resident and `getpid` matches signature.
        let f: unsafe extern "C" fn() -> i32 = unsafe { leaked.symbol(c"getpid") }.unwrap();
        // SAFETY: Calling `getpid` has no preconditions.
        assert_eq!(unsafe { f() }, std::process::id() as i32);
    }
}

#[test]
fn dynlib_compiled_cdylib_canonical_path_and_drop_unload() {
    let tmp = TempDir::new("cdylib");
    let (dll_path, filename) = compile_test_cdylib(tmp.path(), "dynlib_sample");

    let lib = DynLib::open_in_dir(tmp.path(), &filename).unwrap();
    let add_fn: unsafe extern "C" fn(i32, i32) -> i32 =
        // SAFETY: `broadsword_dynlib_add` in the test cdylib has signature `extern "C" fn(i32, i32) -> i32`.
        unsafe { lib.symbol(c"broadsword_dynlib_add") }.unwrap();
    // SAFETY: `broadsword_dynlib_add` is pure integer addition with `lib` kept alive.
    assert_eq!(unsafe { add_fn(19, 23) }, 42);
    drop(lib);

    // Re-open via canonicalized path (covers \\?\ normalization on Windows).
    let canon = fs::canonicalize(&dll_path).unwrap();
    let lib2 = DynLib::open_path(&canon).unwrap();
    assert!(!lib2.path().to_string_lossy().starts_with(r"\\?\"));
    let add_fn2: unsafe extern "C" fn(i32, i32) -> i32 =
        // SAFETY: `broadsword_dynlib_add` in the test cdylib has signature `extern "C" fn(i32, i32) -> i32`.
        unsafe { lib2.symbol_str("broadsword_dynlib_add") }.unwrap();
    // SAFETY: `broadsword_dynlib_add` is pure integer addition with `lib2` kept alive.
    assert_eq!(unsafe { add_fn2(-5, 12) }, 7);
    drop(lib2);

    // On Windows, `remove_file` succeeds only if `Drop` properly called `FreeLibrary`.
    fs::remove_file(&dll_path).unwrap();
}

#[test]
fn dynlib_codec_system_library_allowlist() {
    #[cfg(unix)]
    {
        // Decode-only OS/GPU libraries allow-listed for WP-3 (NVDEC) and WP-4 (VA-API).
        for allowed in [
            "libva.so.2",
            "libva-drm.so.2",
            "libcuda.so.1",
            "libnvcuvid.so.1",
        ] {
            assert!(
                matches!(
                    DynLib::open_path(Path::new(allowed)),
                    Err(DynLibError::InvalidPath { .. })
                ),
                "open_path must still reject bare library name `{allowed}`"
            );
            match DynLib::open_system_library(allowed) {
                Ok(_lib) => {}
                Err(DynLibError::LoadFailed { .. }) => {}
                Err(other) => panic!(
                    "allow-listed system library `{allowed}` must not be rejected by allow-list, got {other:?}"
                ),
            }
        }

        // Encoder / third-party / distro FFmpeg libraries must remain rejected fail-closed.
        for forbidden in [
            "libnvidia-encode.so.1",
            "libavcodec.so.63",
            "libopenh264.so.8",
            "libva.so",
        ] {
            assert!(
                matches!(
                    DynLib::open_system_library(forbidden),
                    Err(DynLibError::InvalidPath { .. })
                ),
                "non-allow-listed library `{forbidden}` must fail closed with InvalidPath"
            );
        }
    }

    #[cfg(windows)]
    {
        // Media Foundation system DLLs allow-listed for WP-5 and WP-F2.
        for allowed in ["mfplat.dll", "mfreadwrite.dll", "MFPLAT.DLL"] {
            assert!(
                matches!(
                    DynLib::open_path(Path::new(allowed)),
                    Err(DynLibError::InvalidPath { .. })
                ),
                "open_path must still reject bare DLL name `{allowed}`"
            );
            match DynLib::open_system_library(allowed) {
                Ok(_lib) => {}
                Err(DynLibError::LoadFailed { .. }) => {}
                Err(other) => panic!(
                    "allow-listed system DLL `{allowed}` must not be rejected by allow-list, got {other:?}"
                ),
            }
        }

        for forbidden in ["nvEncodeAPI64.dll", "avcodec-63.dll", "openh264.dll"] {
            assert!(
                matches!(
                    DynLib::open_system_library(forbidden),
                    Err(DynLibError::InvalidPath { .. })
                ),
                "non-allow-listed DLL `{forbidden}` must fail closed with InvalidPath"
            );
        }
    }
}
