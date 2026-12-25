//! Cross-platform confined SDL3 shared-library loader for audio playback and capture.
//!
//! - On Linux, delegates directly to `window_input::{SDL_INIT_LOCK, load_sdl3}` so audio and
//!   video share the same process-wide SDL initialization mutex and confined SDK lookup.
//! - On Windows (where `window-input` uses Win32 rather than SDL3), owns the process-wide
//!   `SDL_INIT_LOCK` and loads `SDL3.dll` strictly from confined SDK directories (`FORGE_SDL3_DIR`,
//!   `FORGE_NATIVE_ROOT` / `forge.toml`, `BROADSWORD_SDK_PREFIX`, or a bundled DLL beside the
//!   executable) via `foundation::dynlib::DynLib::open_in_dir`, never searching `PATH` or
//!   system directories.

#[cfg(target_os = "linux")]
pub use window_input::sdl3_library_file;
#[cfg(target_os = "linux")]
pub(super) use window_input::{SDL_INIT_LOCK, load_sdl3};

#[cfg(target_os = "windows")]
pub(super) static SDL_INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "windows")]
pub(super) fn load_sdl3() -> Result<foundation::dynlib::DynLib, String> {
    let found = find_sdl3_dll()?;
    foundation::dynlib::DynLib::open_in_dir(&found.dir, SDL3_DLL_NAME).map_err(|e| {
        format!(
            "failed to load {} from {}: {e}",
            found.named.display(),
            found.label
        )
    })
}

/// The SDL3 library this program would load, for shipping it with a game.
#[cfg(target_os = "windows")]
pub fn sdl3_library_file() -> Result<std::path::PathBuf, String> {
    find_sdl3_dll().map(|found| found.dir.join(SDL3_DLL_NAME))
}

/// That library and its licence, which has to go with it.
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub fn sdl3_files() -> Result<[std::path::PathBuf; 2], String> {
    let library = sdl3_library_file()?;
    let folder = library.parent().ok_or("SDL3 lies in no folder")?;
    let places = [
        // Beside an exported game.
        "SDL3-LICENSE.txt",
        // SDL's own Windows download, and our Linux build.
        "LICENSE.txt",
        "../share/licenses/SDL3/LICENSE.txt",
    ];
    let license = (places.iter().map(|place| folder.join(place)))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("the licence of {} is missing", library.display()))?;
    Ok([library, license])
}

#[cfg(target_os = "windows")]
fn find_sdl3_dll() -> Result<FoundDll, String> {
    use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
    let native_base =
        resolve_from_manifest_or_cwd(NativeLib::Base, option_env!("CARGO_MANIFEST_DIR")).ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
    find_sdl3_dll_with(SDL3_DLL_NAME, |k| std::env::var_os(k), native_base, exe_dir)
}

/// Official Windows shared-library name for SDL3.
#[cfg(any(target_os = "windows", test))]
pub(super) const SDL3_DLL_NAME: &str = "SDL3.dll";

/// Pinned SDL3 SDK subdirectory names searched on Windows under configured SDK roots.
#[cfg(any(target_os = "windows", test))]
const WINDOWS_SDL3_SDK_SUBDIRS: &[&str] = &[
    "sdl3-3.4.22-windows-x86_64",
    "sdl3-3.4.22-win64",
    "sdl3-3.4.22",
];

#[cfg(any(target_os = "windows", test))]
#[derive(Debug)]
struct FoundDll {
    dir: std::path::PathBuf,
    named: std::path::PathBuf,
    label: &'static str,
}

#[cfg(any(target_os = "windows", test))]
fn find_dll_confined(
    root: &std::path::Path,
    lib_dir: &std::path::Path,
    dll_name: &str,
    label: &'static str,
) -> Result<FoundDll, String> {
    if !root.is_absolute() || !lib_dir.is_absolute() {
        return Err(format!("{label} must be an absolute SDK library directory"));
    }
    let path = lib_dir.join(dll_name);
    let error = |e: std::io::Error| format!("cannot resolve {} in {label}: {e}", path.display());
    let canon_root = root.canonicalize().map_err(error)?;
    let canon_dir = lib_dir.canonicalize().map_err(error)?;
    let canon_file = path.canonicalize().map_err(error)?;
    if !canon_dir.starts_with(&canon_root) || canon_file.parent() != Some(canon_dir.as_path()) {
        return Err(format!("{} resolves outside {label}", path.display()));
    }
    Ok(FoundDll {
        dir: canon_dir,
        named: path,
        label,
    })
}

#[cfg(any(target_os = "windows", test))]
fn find_sdl3_dll_with<F>(
    dll_name: &str,
    mut env_fn: F,
    native_base: Option<std::path::PathBuf>,
    exe_dir: Option<std::path::PathBuf>,
) -> Result<FoundDll, String>
where
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    use std::path::PathBuf;

    for key in ["SDL3_DYNAMIC_API", "SDL_DYNAMIC_API"] {
        if env_fn(key).is_some_and(|v| !v.is_empty()) {
            return Err(format!("unset {key} to use SDL3 from FORGE_SDL3_DIR"));
        }
    }

    // Explicit FORGE_SDL3_DIR takes precedence and fails closed.
    if let Some(dir) = env_fn("FORGE_SDL3_DIR") {
        let dir = PathBuf::from(dir);
        return find_dll_confined(&dir, &dir, dll_name, "FORGE_SDL3_DIR");
    }

    let mut candidates: Vec<(PathBuf, PathBuf, &'static str)> = Vec::new();
    if let Some(base) = native_base.filter(|p| p.is_absolute()) {
        for sub in WINDOWS_SDL3_SDK_SUBDIRS {
            candidates.push((base.clone(), base.join(sub).join("bin"), "Forge native SDK"));
            candidates.push((base.clone(), base.join(sub).join("lib"), "Forge native SDK"));
            candidates.push((base.clone(), base.join(sub), "Forge native SDK"));
        }
    }

    let sdk_prefix = match env_fn("BROADSWORD_SDK_PREFIX").filter(|v| !v.is_empty()) {
        Some(raw) => {
            let prefix = PathBuf::from(raw);
            if !prefix.is_absolute() {
                return Err("BROADSWORD_SDK_PREFIX must be an absolute SDK directory".to_string());
            }
            Some((prefix, "BROADSWORD_SDK_PREFIX"))
        }
        None => env_fn("LOCALAPPDATA")
            .or_else(|| env_fn("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .map(|h| (h.join("broadsword-sdk"), "Broadsword SDK")),
    };
    if let Some((prefix, label)) = sdk_prefix {
        for sub in WINDOWS_SDL3_SDK_SUBDIRS {
            candidates.push((prefix.clone(), prefix.join(sub).join("bin"), label));
            candidates.push((prefix.clone(), prefix.join(sub).join("lib"), label));
            candidates.push((prefix.clone(), prefix.join(sub), label));
        }
    }

    // Bundled DLL beside a packaged executable (strictly confined to the executable directory).
    if let Some(dir) = exe_dir.filter(|p| p.is_absolute()) {
        candidates.push((dir.clone(), dir, "executable directory"));
    }

    let mut searched = Vec::new();
    for (root, lib_dir, label) in candidates {
        let path = lib_dir.join(dll_name);
        match path.symlink_metadata() {
            Ok(_) => return find_dll_confined(&root, &lib_dir, dll_name, label),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                searched.push(lib_dir.display().to_string());
            }
            Err(err) => {
                return Err(format!(
                    "cannot inspect {} in {label}: {err}",
                    path.display()
                ));
            }
        }
    }

    let detail = if searched.is_empty() {
        String::new()
    } else {
        format!(" (searched: {})", searched.join(", "))
    };
    Err(format!(
        "SDL3 SDK library {dll_name} not found in configured SDK folders{detail}; \
         set FORGE_SDL3_DIR to the absolute SDL3 SDK directory containing {dll_name}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;

    #[test]
    fn windows_sdl3_dll_discovery_enforces_confinement_and_precedence() {
        let root = std::env::temp_dir().join(format!("forge-win-sdl3-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sdk_bin = root.join("sdl3-3.4.22-windows-x86_64").join("bin");
        fs::create_dir_all(&sdk_bin).unwrap();
        let dll = sdk_bin.join(SDL3_DLL_NAME);
        fs::write(&dll, b"stub").unwrap();

        // Rejects SDL_DYNAMIC_API / SDL3_DYNAMIC_API hijacking.
        let err = find_sdl3_dll_with(
            SDL3_DLL_NAME,
            |k| (k == "SDL_DYNAMIC_API").then(|| OsString::from("other.dll")),
            Some(root.clone()),
            None,
        )
        .unwrap_err();
        assert!(err.contains("unset SDL_DYNAMIC_API"), "{err}");

        // Rejects relative FORGE_SDL3_DIR.
        let err = find_sdl3_dll_with(
            SDL3_DLL_NAME,
            |k| (k == "FORGE_SDL3_DIR").then(|| OsString::from("relative/dir")),
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("absolute SDK"), "{err}");

        // Resolves confined SDK bin/SDL3.dll from native_base.
        let found = find_sdl3_dll_with(SDL3_DLL_NAME, |_| None, Some(root.clone()), None).unwrap();
        assert_eq!(found.dir, sdk_bin.canonicalize().unwrap());
        assert_eq!(found.named, sdk_bin.join(SDL3_DLL_NAME));
        assert_eq!(found.label, "Forge native SDK");

        // Resolves bundled executable-directory DLL when no SDK root has it.
        let exe_dir = root.join("packaged");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::write(exe_dir.join(SDL3_DLL_NAME), b"stub").unwrap();
        let found =
            find_sdl3_dll_with(SDL3_DLL_NAME, |_| None, None, Some(exe_dir.clone())).unwrap();
        assert_eq!(found.dir, exe_dir.canonicalize().unwrap());
        assert_eq!(found.label, "executable directory");

        // Fails cleanly when absent everywhere.
        let err = find_sdl3_dll_with(SDL3_DLL_NAME, |_| None, None, None).unwrap_err();
        assert!(err.contains("set FORGE_SDL3_DIR"), "{err}");

        let _ = fs::remove_dir_all(&root);
    }
}
