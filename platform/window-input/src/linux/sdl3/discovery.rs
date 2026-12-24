//! Confined SDL3 lookup shared by the audio and video loaders.

use foundation::dynlib::DynLib;
use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Default Linux shared-object SONAME for SDL3 (no hardcoded filesystem paths).
pub const SDL3_SONAME: &str = "libSDL3.so.0";

/// Pinned source-built SDL3 SDK package directory names searched under configured SDK roots.
const SDL3_SDK_SUBDIRS: &[&str] = &["sdl3-3.4.22-linux-x86_64", "sdl3-3.4.22"];

/// A library file that passed the confinement checks.
struct Found {
    file: PathBuf,
    /// The name it was found under, before following the SONAME symlink.
    named: PathBuf,
    label: &'static str,
}

/// Resolve only inside the configured SDK root and library directory.
/// Allow the usual in-directory SONAME symlink, but reject links escaping
/// either the library directory or the SDK root before executing any library code.
fn find_sdl3_library_confined(
    root: &Path,
    lib_dir: &Path,
    soname: &str,
    label: &'static str,
) -> Result<Found, String> {
    if !root.is_absolute() || !lib_dir.is_absolute() {
        return Err(format!("{label} must be an absolute SDK library directory"));
    }
    let path = lib_dir.join(soname);
    let error = |e: std::io::Error| format!("cannot resolve {} in {label}: {e}", path.display());
    let canon_root = root.canonicalize().map_err(error)?;
    let canon_dir = lib_dir.canonicalize().map_err(error)?;
    let canon_file = path.canonicalize().map_err(error)?;
    if !canon_dir.starts_with(&canon_root) || canon_file.parent() != Some(canon_dir.as_path()) {
        return Err(format!("{} resolves outside {label}", path.display()));
    }
    Ok(Found {
        file: canon_file,
        named: path,
        label,
    })
}

pub(super) fn resolve_sdl3_library(soname: &str) -> Result<DynLib, String> {
    let native_base =
        resolve_from_manifest_or_cwd(NativeLib::Base, option_env!("CARGO_MANIFEST_DIR")).ok();
    resolve_sdl3_library_with(soname, |k| std::env::var_os(k), native_base)
}

/// The SDL3 library this process would load, without loading it. A game
/// package copies this file so the game runs where no SDK is installed.
pub fn sdl3_library_file() -> Result<PathBuf, String> {
    let native_base =
        resolve_from_manifest_or_cwd(NativeLib::Base, option_env!("CARGO_MANIFEST_DIR")).ok();
    Ok(find_sdl3_library_with(SDL3_SONAME, |k| std::env::var_os(k), native_base)?.file)
}

pub(super) fn resolve_sdl3_library_with<F>(
    soname: &str,
    env_fn: F,
    native_base: Option<PathBuf>,
) -> Result<DynLib, String>
where
    F: FnMut(&str) -> Option<OsString>,
{
    let found = find_sdl3_library_with(soname, env_fn, native_base)?;
    DynLib::open_path(&found.file).map_err(|e| {
        format!(
            "failed to load {} from {}: {e}",
            found.named.display(),
            found.label
        )
    })
}

fn find_sdl3_library_with<F>(
    soname: &str,
    mut env_fn: F,
    native_base: Option<PathBuf>,
) -> Result<Found, String>
where
    F: FnMut(&str) -> Option<OsString>,
{
    // SDL itself can redirect all entry points to a different shared library.
    for key in ["SDL3_DYNAMIC_API", "SDL_DYNAMIC_API"] {
        if env_fn(key).is_some_and(|v| !v.is_empty()) {
            return Err(format!("unset {key} to use SDL3 from FORGE_SDL3_DIR"));
        }
    }

    // Explicit FORGE_SDL3_DIR takes precedence and always fails closed (never falls back).
    if let Some(dir) = env_fn("FORGE_SDL3_DIR") {
        let dir = PathBuf::from(dir);
        return find_sdl3_library_confined(&dir, &dir, soname, "FORGE_SDL3_DIR");
    }

    // Otherwise discover the source-built SDL3 SDK strictly from configured SDK roots:
    // 1. Forge's configured native root (`FORGE_NATIVE_ROOT` / `forge.toml` `native_dir`).
    // 2. Broadsword's configured SDK prefix (`BROADSWORD_SDK_PREFIX`, defaulting to
    //    `$HOME/.local/share/broadsword-sdk`).
    // System library directories (e.g. `/usr/lib`) are never searched.
    let mut candidates: Vec<(PathBuf, PathBuf, &'static str)> = Vec::new();
    if let Some(base) = native_base.filter(|p| p.is_absolute()) {
        for sub in SDL3_SDK_SUBDIRS {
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
        None => env_fn("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .map(|h| (h.join(".local/share/broadsword-sdk"), "Broadsword SDK")),
    };
    if let Some((prefix, label)) = sdk_prefix {
        for sub in SDL3_SDK_SUBDIRS {
            candidates.push((prefix.clone(), prefix.join(sub).join("lib"), label));
        }
    }

    let mut searched = Vec::new();
    for (root, lib_dir, label) in candidates {
        let path = lib_dir.join(soname);
        match path.symlink_metadata() {
            Ok(_) => {
                // Present (file or symlink): enforce confinement and fail closed.
                return find_sdl3_library_confined(&root, &lib_dir, soname, label);
            }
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
        "SDL3 SDK library {soname} not found in configured SDK folders{detail}; \
         set FORGE_SDL3_DIR to the absolute SDL3 SDK directory containing {soname}"
    ))
}
