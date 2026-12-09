//! Shared path resolution for the staged PROJ + GDAL native package (`NativeLib::ProjGdal`).

use std::path::{Path, PathBuf};

use foundation::native::{CONFIG_FILE, NativeError, NativeLib, NativeLocator};

/// Resolved layout of the staged PROJ + GDAL distribution (`shared/native/proj-gdal-3.13.3`).
#[derive(Debug, Clone)]
pub(crate) struct ProjGdalLayout {
    pub lib_dir: PathBuf,
    pub proj_lib_name: &'static str,
    pub gdal_lib_name: &'static str,
    pub proj_data_dir: PathBuf,
    pub proj_db_path: PathBuf,
    pub gdal_data_dir: PathBuf,
}

#[cfg(windows)]
const PROJ_LIB_CANDIDATES: &[&str] = &["proj_9.dll", "proj.dll"];
#[cfg(target_os = "linux")]
const PROJ_LIB_CANDIDATES: &[&str] = &["libproj.so", "libproj.so.25"];
#[cfg(target_os = "macos")]
const PROJ_LIB_CANDIDATES: &[&str] = &["libproj.dylib", "libproj.25.dylib"];

#[cfg(windows)]
const GDAL_LIB_CANDIDATES: &[&str] = &["gdal.dll", "gdal313.dll"];
#[cfg(target_os = "linux")]
const GDAL_LIB_CANDIDATES: &[&str] = &["libgdal.so", "libgdal.so.38"];
#[cfg(target_os = "macos")]
const GDAL_LIB_CANDIDATES: &[&str] = &["libgdal.dylib"];

const LIB_SUBDIRS: &[&str] = &["Library/bin", "bin", "lib", "Library/lib"];
const PROJ_SHARE_SUBDIRS: &[&str] = &["Library/share/proj", "share/proj"];
const GDAL_SHARE_SUBDIRS: &[&str] = &["Library/share/gdal", "share/gdal"];

/// Discover the `NativeLib::ProjGdal` root directory via `broadsword.toml` or `BROADSWORD_PROJ_GDAL_DIR`.
pub(crate) fn discover_proj_gdal_root() -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(manifest_dir);
        if p.is_dir() {
            candidates.push(p.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.to_path_buf());
    }

    let mut last_err: Option<String> = None;
    for start in &candidates {
        for ancestor in start.ancestors() {
            let cfg = ancestor.join(CONFIG_FILE);
            if !cfg.is_file() {
                continue;
            }
            match NativeLocator::from_config_file(&cfg) {
                Ok(loc) => match loc.resolve(NativeLib::ProjGdal) {
                    Ok(resolved) => return Ok(resolved),
                    Err(NativeError::MissingKey { .. }) => {
                        last_err = Some(format!(
                            "missing `{}` in {}",
                            NativeLib::ProjGdal.config_key(),
                            cfg.display()
                        ));
                    }
                    Err(other) => return Err(other.to_string()),
                },
                Err(NativeError::InvalidConfigSyntax { .. }) => {
                    // Crate-level `broadsword.toml` files contain `[crate]` metadata; continue
                    // walking up to the workspace/root `broadsword.toml`.
                    last_err = Some(format!("skipping non-root {}", cfg.display()));
                }
                Err(other) => return Err(other.to_string()),
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        "could not discover root broadsword.toml from manifest dir, cwd, or executable dir"
            .to_string()
    }))
}

/// Resolve the PROJ/GDAL libraries and data directories inside `root_dir`.
pub(crate) fn resolve_layout(root_dir: &Path) -> Result<ProjGdalLayout, String> {
    if root_dir.as_os_str().is_empty() || !root_dir.is_dir() {
        return Err(format!(
            "PROJ/GDAL native root directory does not exist: {}",
            root_dir.display()
        ));
    }

    let (lib_dir, proj_lib_name, gdal_lib_name) = find_lib_dir(root_dir)?;
    let proj_data_dir = find_proj_data_dir(root_dir)?;
    let proj_db_path = proj_data_dir.join("proj.db");
    let gdal_data_dir = find_gdal_data_dir(root_dir)?;

    Ok(ProjGdalLayout {
        lib_dir,
        proj_lib_name,
        gdal_lib_name,
        proj_data_dir,
        proj_db_path,
        gdal_data_dir,
    })
}

fn find_lib_dir(root_dir: &Path) -> Result<(PathBuf, &'static str, &'static str), String> {
    for sub in LIB_SUBDIRS {
        let dir = root_dir.join(sub);
        if !dir.is_dir() {
            continue;
        }
        let proj_name = PROJ_LIB_CANDIDATES
            .iter()
            .copied()
            .find(|name| dir.join(name).is_file());
        let gdal_name = GDAL_LIB_CANDIDATES
            .iter()
            .copied()
            .find(|name| dir.join(name).is_file());
        if let (Some(proj), Some(gdal)) = (proj_name, gdal_name) {
            return Ok((dir, proj, gdal));
        }
    }
    Err(format!(
        "could not find PROJ ({PROJ_LIB_CANDIDATES:?}) and GDAL ({GDAL_LIB_CANDIDATES:?}) shared libraries under {}",
        root_dir.display()
    ))
}

fn find_proj_data_dir(root_dir: &Path) -> Result<PathBuf, String> {
    for sub in PROJ_SHARE_SUBDIRS {
        let dir = root_dir.join(sub);
        if dir.join("proj.db").is_file() {
            return Ok(dir);
        }
    }
    Err(format!(
        "could not find proj.db in {PROJ_SHARE_SUBDIRS:?} under {}",
        root_dir.display()
    ))
}

fn find_gdal_data_dir(root_dir: &Path) -> Result<PathBuf, String> {
    for sub in GDAL_SHARE_SUBDIRS {
        let dir = root_dir.join(sub);
        if dir.is_dir() {
            return Ok(dir);
        }
    }
    Err(format!(
        "could not find GDAL data directory in {GDAL_SHARE_SUBDIRS:?} under {}",
        root_dir.display()
    ))
}

pub(crate) fn path_to_cstring(path: &Path) -> Result<std::ffi::CString, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))?;
    std::ffi::CString::new(s).map_err(|_| format!("path contains interior NUL: {}", path.display()))
}
