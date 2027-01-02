//! Zero-dependency native-library path locator for Forge (`forge.toml` + env overrides).
//!
//! Resolution order:
//! 1. Explicit per-library environment variable `FORGE_<LIB>_DIR` (with compat fallback to
//!    `BROADSWORD_<LIB>_DIR` when non-empty).
//! 2. `FORGE_NATIVE_ROOT` environment variable, resolving `<FORGE_NATIVE_ROOT>/<pkg>`,
//!    `<FORGE_NATIVE_ROOT>/shared/native/<pkg>`, or target-qualified `<pkg>-linux-x86_64`
//!    SDK prefixes without `..` traversal or symlink escape.
//! 3. Walk up from `start_dir` (`CARGO_MANIFEST_DIR`, `current_dir`, or `current_exe().parent()`)
//!    for `forge.toml` (skipping `[crate]` metadata manifests). Staged `shared/native/<pkg>` is
//!    preferred first when present on disk; otherwise target-qualified SDK prefixes under
//!    `BROADSWORD_SDK_PREFIX` (or `$HOME/.local/share/broadsword-sdk` on Linux x86_64 when
//!    present) are probed strictly confined.
//! 4. Only when `FORGE_ALLOW_HARNESS_CONFIG=1`, allow fallback walk-up to `broadsword.toml`.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const CONFIG_FILE: &str = "forge.toml";
pub const HARNESS_CONFIG_FILE: &str = "broadsword.toml";
pub const FORGE_NATIVE_ROOT_ENV: &str = "FORGE_NATIVE_ROOT";
pub const BROADSWORD_SDK_PREFIX_ENV: &str = "BROADSWORD_SDK_PREFIX";
pub const BRIDGES_SUBDIR: &str = "bridges";
pub const FORGE_ALLOW_HARNESS_CONFIG_ENV: &str = "FORGE_ALLOW_HARNESS_CONFIG";
pub const FORGE_SCRATCH_DIR_ENV: &str = "FORGE_SCRATCH_DIR";
pub const HARNESS_SCRATCH_DIR_ENV: &str = "BROADSWORD_SCRATCH_DIR";

/// Supported native-library directory keys in `forge.toml` and environment overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeLib {
    /// Base native directory (`FORGE_NATIVE_DIR` / `native_dir`).
    Base,
    /// LGPL FFmpeg (`FORGE_FFMPEG_DIR` / `native_ffmpeg_dir`).
    Ffmpeg,
    /// OpenColorIO (`FORGE_OCIO_DIR` / `native_ocio_dir`).
    Ocio,
    /// CLAP audio plugin SDK (`FORGE_CLAP_DIR` / `native_clap_dir`).
    Clap,
    /// LLDB DAP debugger (`FORGE_LLDB_DAP_DIR` / `native_lldb_dap_dir`).
    LldbDap,
    /// OpenCASCADE Technology (`FORGE_OCCT_DIR` / `native_occt_dir`).
    Occt,
    /// PROJ + GDAL (`FORGE_PROJ_GDAL_DIR` / `native_proj_gdal_dir`).
    ProjGdal,
    /// OpenUSD fixtures (`FORGE_USD_FIXTURES_DIR` / `native_usd_fixtures_dir`).
    UsdFixtures,
    /// Optional headless Pixar OpenUSD C++ SDK (`FORGE_OPENUSD_DIR` / `native_openusd_dir`).
    OpenUsd,
    /// Optional Intel Open Image Denoise SDK (`FORGE_OIDN_DIR` / `native_oidn_dir`).
    Oidn,
}

impl NativeLib {
    pub const ALL: [Self; 10] = [
        Self::Base,
        Self::Ffmpeg,
        Self::Ocio,
        Self::Clap,
        Self::LldbDap,
        Self::Occt,
        Self::ProjGdal,
        Self::UsdFixtures,
        Self::OpenUsd,
        Self::Oidn,
    ];

    #[inline]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Base => "FORGE_NATIVE_DIR",
            Self::Ffmpeg => "FORGE_FFMPEG_DIR",
            Self::Ocio => "FORGE_OCIO_DIR",
            Self::Clap => "FORGE_CLAP_DIR",
            Self::LldbDap => "FORGE_LLDB_DAP_DIR",
            Self::Occt => "FORGE_OCCT_DIR",
            Self::ProjGdal => "FORGE_PROJ_GDAL_DIR",
            Self::UsdFixtures => "FORGE_USD_FIXTURES_DIR",
            Self::OpenUsd => "FORGE_OPENUSD_DIR",
            Self::Oidn => "FORGE_OIDN_DIR",
        }
    }

    #[inline]
    pub const fn compat_env_var(self) -> &'static str {
        match self {
            Self::Base => "BROADSWORD_NATIVE_DIR",
            Self::Ffmpeg => "BROADSWORD_FFMPEG_DIR",
            Self::Ocio => "BROADSWORD_OCIO_DIR",
            Self::Clap => "BROADSWORD_CLAP_DIR",
            Self::LldbDap => "BROADSWORD_LLDB_DAP_DIR",
            Self::Occt => "BROADSWORD_OCCT_DIR",
            Self::ProjGdal => "BROADSWORD_PROJ_GDAL_DIR",
            Self::UsdFixtures => "BROADSWORD_USD_FIXTURES_DIR",
            Self::OpenUsd => "BROADSWORD_OPENUSD_DIR",
            Self::Oidn => "BROADSWORD_OIDN_DIR",
        }
    }

    #[inline]
    pub const fn config_key(self) -> &'static str {
        match self {
            Self::Base => "native_dir",
            Self::Ffmpeg => "native_ffmpeg_dir",
            Self::Ocio => "native_ocio_dir",
            Self::Clap => "native_clap_dir",
            Self::LldbDap => "native_lldb_dap_dir",
            Self::Occt => "native_occt_dir",
            Self::ProjGdal => "native_proj_gdal_dir",
            Self::UsdFixtures => "native_usd_fixtures_dir",
            Self::OpenUsd => "native_openusd_dir",
            Self::Oidn => "native_oidn_dir",
        }
    }

    /// Default package subdirectory from `native/manifest.toml` (empty for `Base`).
    #[inline]
    pub const fn pkg_subdir(self) -> &'static str {
        match self {
            Self::Base => "",
            Self::Ffmpeg => "ffmpeg-lgpl-9.1",
            Self::Ocio => "opencolorio-2.6.0",
            Self::Clap => "clap-1.2.11",
            Self::LldbDap => "lldb-dap-23.1.7",
            Self::Occt => "occt-8.0.2",
            Self::ProjGdal => "proj-gdal-3.13.3",
            Self::UsdFixtures => "openusd-fixtures",
            Self::OpenUsd => "openusd-26.08",
            Self::Oidn => "oidn-2.5.1",
        }
    }

    /// Default repository-relative directory from `native/manifest.toml`.
    #[inline]
    pub const fn manifest_rel_dir(self) -> &'static str {
        match self {
            Self::Base => "shared/native",
            Self::Ffmpeg => "shared/native/ffmpeg-lgpl-9.1",
            Self::Ocio => "shared/native/opencolorio-2.6.0",
            Self::Clap => "shared/native/clap-1.2.11",
            Self::LldbDap => "shared/native/lldb-dap-23.1.7",
            Self::Occt => "shared/native/occt-8.0.2",
            Self::ProjGdal => "shared/native/proj-gdal-3.13.3",
            Self::UsdFixtures => "shared/native/openusd-fixtures",
            Self::OpenUsd => "shared/native/openusd-26.08",
            Self::Oidn => "shared/native/oidn-2.5.1",
        }
    }

    /// Target-qualified source-built SDK subdirectory candidates (e.g. `<pkg>-linux-x86_64`)
    /// matching `native/manifest.toml` `[packages.targets.<target>].install_prefix`
    /// (empty for `Base` and platform-neutral packages).
    #[inline]
    pub const fn target_sdk_subdirs(self) -> &'static [&'static str] {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            match self {
                Self::Base => &[],
                Self::Ffmpeg => &["ffmpeg-lgpl-9.1-linux-x86_64"],
                Self::Ocio => &["opencolorio-2.6.0-linux-x86_64"],
                Self::Clap => &["clap-1.2.11-linux-x86_64"],
                Self::LldbDap => &["lldb-dap-23.1.7-linux-x86_64"],
                Self::Occt => &["occt-8.0.2-linux-x86_64"],
                Self::ProjGdal => &[
                    "proj-gdal-9.9.0-3.13.3-linux-x86_64",
                    "proj-gdal-3.13.3-linux-x86_64",
                ],
                Self::UsdFixtures => &[],
                Self::OpenUsd => &[
                    "openusd-native-26.08-linux-x86_64",
                    "openusd-26.08-linux-x86_64",
                ],
                Self::Oidn => &["oidn-2.5.1-linux-x86_64"],
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = self;
            &[]
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeError {
    ConfigNotFound {
        start_dir: PathBuf,
    },
    Io {
        path: PathBuf,
        message: String,
    },
    MissingKey {
        key: String,
        config_path: PathBuf,
    },
    InvalidRelativePath {
        source: String,
        value: String,
        reason: &'static str,
    },
    PathEscapesRoot {
        root: PathBuf,
        resolved: PathBuf,
    },
    InvalidConfigSyntax {
        config_path: PathBuf,
        line: usize,
        detail: String,
    },
}

impl fmt::Display for NativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigNotFound { start_dir } => write!(
                f,
                "could not locate {CONFIG_FILE} walking up from {} (or {FORGE_NATIVE_ROOT_ENV})",
                start_dir.display()
            ),
            Self::Io { path, message } => {
                write!(f, "I/O error at {}: {message}", path.display())
            }
            Self::MissingKey { key, config_path } => write!(
                f,
                "missing required key `{key}` in {}",
                config_path.display()
            ),
            Self::InvalidRelativePath {
                source,
                value,
                reason,
            } => write!(
                f,
                "invalid relative native path `{value}` from {source}: {reason}"
            ),
            Self::PathEscapesRoot { root, resolved } => write!(
                f,
                "resolved path {} escapes repo root {}",
                resolved.display(),
                root.display()
            ),
            Self::InvalidConfigSyntax {
                config_path,
                line,
                detail,
            } => write!(
                f,
                "invalid syntax in {} at line {line}: {detail}",
                config_path.display()
            ),
        }
    }
}

impl std::error::Error for NativeError {}

/// Loaded `forge.toml` (or compat `broadsword.toml` when opted in) native-path configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLocator {
    root: PathBuf,
    config_path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl NativeLocator {
    /// Discover `forge.toml` by walking up from `start_dir` and parse its flat string entries.
    pub fn discover(start_dir: &Path) -> Result<Self, NativeError> {
        Self::discover_with_env(start_dir, |var| std::env::var(var).ok())
    }

    /// Discover `forge.toml` (or compat `broadsword.toml` iff `FORGE_ALLOW_HARNESS_CONFIG=1`)
    /// using a caller-supplied environment lookup function.
    pub fn discover_with_env<F>(start_dir: &Path, env_fn: F) -> Result<Self, NativeError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let config_path = find_config_with_env(start_dir, env_fn)?;
        Self::from_config_file(&config_path)
    }

    /// Load from an explicit `forge.toml` file path.
    pub fn from_config_file(config_path: &Path) -> Result<Self, NativeError> {
        let abs_config = if config_path.is_relative() {
            std::env::current_dir()
                .map_err(|e| NativeError::Io {
                    path: config_path.to_path_buf(),
                    message: e.to_string(),
                })?
                .join(config_path)
        } else {
            config_path.to_path_buf()
        };
        let text = fs::read_to_string(&abs_config).map_err(|e| NativeError::Io {
            path: abs_config.clone(),
            message: e.to_string(),
        })?;
        let entries = parse_flat_toml(&text, &abs_config)?;
        let root = abs_config
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .ok_or_else(|| NativeError::Io {
                path: abs_config.clone(),
                message: "config file has no parent directory".to_string(),
            })?;
        Ok(Self {
            root,
            config_path: abs_config,
            entries,
        })
    }

    #[inline]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[inline]
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    #[inline]
    pub fn raw_entry(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Resolve a `NativeLib` using `FORGE_*` / `FORGE_NATIVE_ROOT` overrides or `forge.toml`.
    pub fn resolve(&self, lib: NativeLib) -> Result<PathBuf, NativeError> {
        self.resolve_with_env(lib, |var| std::env::var(var).ok())
    }

    /// Resolve a `NativeLib` using a caller-supplied environment lookup function.
    pub fn resolve_with_env<F>(&self, lib: NativeLib, mut env_fn: F) -> Result<PathBuf, NativeError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        if let Some(resolved) = resolve_env_override_under_root(&self.root, lib, &mut env_fn)? {
            return Ok(resolved);
        }
        let configured = self.resolve_config_key(lib.config_key())?;
        if lib == NativeLib::Base || configured.is_dir() {
            return Ok(configured);
        }
        if let Some(raw_cfg) = self.entries.get(lib.config_key())
            && let Ok(rel_cfg) = validate_relative_path(lib.config_key(), raw_cfg)
            && let Some(parent_rel) = rel_cfg.parent().filter(|p| !p.as_os_str().is_empty())
        {
            for sdk_sub in lib.target_sdk_subdirs() {
                let candidate_rel = parent_rel.join(sdk_sub);
                if dir_or_symlink_present(&self.root.join(&candidate_rel))
                    && let Some(candidate_str) = candidate_rel.to_str()
                {
                    return resolve_under_root(&self.root, lib.config_key(), candidate_str);
                }
            }
        }
        if let Some(sdk_dir) = resolve_sdk_prefix_with_env(lib, &mut env_fn)? {
            return Ok(sdk_dir);
        }
        Ok(configured)
    }

    /// Resolve an arbitrary flat `key = "value"` relative path from `forge.toml` under `root`.
    pub fn resolve_config_key(&self, key: &str) -> Result<PathBuf, NativeError> {
        let raw = self
            .entries
            .get(key)
            .ok_or_else(|| NativeError::MissingKey {
                key: key.to_string(),
                config_path: self.config_path.clone(),
            })?;
        resolve_under_root(&self.root, key, raw)
    }
}

fn is_crate_metadata_toml(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .any(|raw| strip_comment(raw).trim() == "[crate]")
}

fn is_workspace_harness_toml(path: &Path) -> bool {
    if is_crate_metadata_toml(path) {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(entries) = parse_flat_toml(&text, path) else {
        return false;
    };
    entries.contains_key("native_dir")
        || entries.contains_key("scratch_dir")
        || entries.contains_key("root")
        || NativeLib::ALL
            .iter()
            .any(|lib| entries.contains_key(lib.config_key()))
}

fn anchor_dir(start_dir: &Path) -> Result<PathBuf, NativeError> {
    let anchored = if start_dir.is_relative() {
        std::env::current_dir()
            .map_err(|e| NativeError::Io {
                path: start_dir.to_path_buf(),
                message: e.to_string(),
            })?
            .join(start_dir)
    } else {
        start_dir.to_path_buf()
    };
    Ok(anchored)
}

/// Walk up from `start_dir` (anchoring relative paths to `current_dir`) to find `forge.toml`,
/// skipping crate-local `[crate]` metadata manifests.
///
/// Only falls back to `broadsword.toml` when `FORGE_ALLOW_HARNESS_CONFIG=1`.
pub fn find_config(start_dir: &Path) -> Result<PathBuf, NativeError> {
    find_config_with_env(start_dir, |var| std::env::var(var).ok())
}

/// Same as [`find_config`], using a caller-supplied environment lookup function.
pub fn find_config_with_env<F>(start_dir: &Path, mut env_fn: F) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    let anchored = anchor_dir(start_dir)?;
    let search_start = if anchored.is_file() {
        anchored.parent().unwrap_or(anchored.as_path())
    } else {
        anchored.as_path()
    };

    for ancestor in search_start.ancestors() {
        let candidate = ancestor.join(CONFIG_FILE);
        if candidate.is_file() && !is_crate_metadata_toml(&candidate) {
            return Ok(candidate);
        }
    }

    if env_fn(FORGE_ALLOW_HARNESS_CONFIG_ENV).as_deref() == Some("1") {
        for ancestor in search_start.ancestors() {
            let candidate = ancestor.join(HARNESS_CONFIG_FILE);
            if candidate.is_file() && is_workspace_harness_toml(&candidate) {
                return Ok(candidate);
            }
        }
    }

    Err(NativeError::ConfigNotFound {
        start_dir: anchored,
    })
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else {
            match ch {
                '"' => in_quote = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_toml_basic_string(
    val: &str,
    config_path: &Path,
    line_no: usize,
) -> Result<String, NativeError> {
    let Some(rest) = val.strip_prefix('"') else {
        return Err(NativeError::InvalidConfigSyntax {
            config_path: config_path.to_path_buf(),
            line: line_no,
            detail: "expected opening `\"`".to_string(),
        });
    };
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    return Err(NativeError::InvalidConfigSyntax {
                        config_path: config_path.to_path_buf(),
                        line: line_no,
                        detail: format!("unsupported escape `\\{other}`"),
                    });
                }
                None => {
                    return Err(NativeError::InvalidConfigSyntax {
                        config_path: config_path.to_path_buf(),
                        line: line_no,
                        detail: "unterminated string literal".to_string(),
                    });
                }
            }
        } else if ch == '"' {
            closed = true;
            break;
        } else {
            out.push(ch);
        }
    }
    if !closed || !chars.as_str().trim().is_empty() {
        return Err(NativeError::InvalidConfigSyntax {
            config_path: config_path.to_path_buf(),
            line: line_no,
            detail: if !closed {
                "unterminated string literal".to_string()
            } else {
                "unexpected trailing tokens after string literal".to_string()
            },
        });
    }
    Ok(out)
}

/// Parse flat `key = "value"` string entries (allowing `#` comments and integer settings),
/// rejecting duplicate keys and supporting `\"` / `\\` TOML escapes.
pub fn parse_flat_toml(
    text: &str,
    config_path: &Path,
) -> Result<BTreeMap<String, String>, NativeError> {
    let mut map = BTreeMap::new();
    let mut seen_keys = BTreeSet::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let (key, val) = line
            .split_once('=')
            .ok_or_else(|| NativeError::InvalidConfigSyntax {
                config_path: config_path.to_path_buf(),
                line: line_no,
                detail: "expected `key = value`".to_string(),
            })?;
        let key = key.trim();
        let val = val.trim();
        if key.is_empty() {
            return Err(NativeError::InvalidConfigSyntax {
                config_path: config_path.to_path_buf(),
                line: line_no,
                detail: "empty key".to_string(),
            });
        }
        if !seen_keys.insert(key.to_string()) {
            return Err(NativeError::InvalidConfigSyntax {
                config_path: config_path.to_path_buf(),
                line: line_no,
                detail: format!("duplicate key `{key}`"),
            });
        }
        if val.starts_with('"') {
            let parsed = parse_toml_basic_string(val, config_path, line_no)?;
            map.insert(key.to_string(), parsed);
        } else if val.parse::<i64>().is_err() {
            return Err(NativeError::InvalidConfigSyntax {
                config_path: config_path.to_path_buf(),
                line: line_no,
                detail: format!("`{val}` is not a quoted string or integer"),
            });
        }
    }
    Ok(map)
}

/// Strictly validate a relative native path, rejecting empty values, NUL bytes, leading `/` or `\`,
/// Windows drive prefixes (`C:...`), UNC prefixes (`\\...`), and any `..` traversal segment.
pub fn validate_relative_path(source: &str, raw: &str) -> Result<PathBuf, NativeError> {
    let err = |reason: &'static str| NativeError::InvalidRelativePath {
        source: source.to_string(),
        value: raw.to_string(),
        reason,
    };

    if raw.trim().is_empty() {
        return Err(err("path must not be empty"));
    }
    if raw.contains('\0') {
        return Err(err("path must not contain NUL bytes"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(err("leading slash or UNC path is not allowed"));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(err("Windows drive prefix is not allowed"));
    }

    let mut clean = PathBuf::new();
    for segment in raw.split(['/', '\\']) {
        if segment == ".." {
            return Err(err("`..` parent traversal is not allowed"));
        }
        if segment.is_empty() || segment == "." {
            continue;
        }
        clean.push(segment);
    }

    for comp in Path::new(raw).components() {
        match comp {
            Component::Prefix(_) => return Err(err("path prefix is not allowed")),
            Component::RootDir => return Err(err("root directory prefix is not allowed")),
            Component::ParentDir => return Err(err("`..` parent traversal is not allowed")),
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(err("path resolves to empty relative path"));
    }
    Ok(clean)
}

/// Normalize `.` and `..` components lexically without touching the filesystem.
fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    Some(out)
}

/// Resolve a validated relative path under `root`, guaranteeing the result cannot escape `root`
/// either lexically or through existing filesystem symlinks/junctions.
pub fn resolve_under_root(root: &Path, source: &str, raw: &str) -> Result<PathBuf, NativeError> {
    let rel = validate_relative_path(source, raw)?;
    let norm_root = normalize_lexical(root).unwrap_or_else(|| root.to_path_buf());
    let joined = norm_root.join(&rel);
    let norm_joined = normalize_lexical(&joined).ok_or_else(|| NativeError::PathEscapesRoot {
        root: norm_root.clone(),
        resolved: joined.clone(),
    })?;
    if !norm_joined.starts_with(&norm_root) {
        return Err(NativeError::PathEscapesRoot {
            root: norm_root,
            resolved: norm_joined,
        });
    }

    if let Ok(canon_root) = fs::canonicalize(&norm_root) {
        let mut probe = norm_joined.as_path();
        loop {
            if probe.exists() || probe.symlink_metadata().is_ok() {
                let canon_probe = fs::canonicalize(probe).map_err(|e| NativeError::Io {
                    path: probe.to_path_buf(),
                    message: e.to_string(),
                })?;
                if !canon_probe.starts_with(&canon_root) {
                    return Err(NativeError::PathEscapesRoot {
                        root: canon_root,
                        resolved: canon_probe,
                    });
                }
                break;
            }
            match probe.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => probe = parent,
                _ => break,
            }
        }
    }

    Ok(norm_joined)
}

/// Returns true if `path` exists as a directory or as any symlink (routing symlinks through
/// `resolve_under_root` so escaping or dangling symlinks fail closed instead of being skipped).
fn dir_or_symlink_present(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink() || meta.is_dir(),
        Err(_) => false,
    }
}

fn validate_absolute_prefix(source: &str, raw: &str) -> Result<PathBuf, NativeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NativeError::InvalidRelativePath {
            source: source.to_string(),
            value: raw.to_string(),
            reason: "SDK prefix must not be empty",
        });
    }
    if trimmed.contains('\0') {
        return Err(NativeError::InvalidRelativePath {
            source: source.to_string(),
            value: raw.to_string(),
            reason: "SDK prefix must not contain NUL bytes",
        });
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(NativeError::InvalidRelativePath {
            source: source.to_string(),
            value: raw.to_string(),
            reason: "BROADSWORD_SDK_PREFIX must be an absolute directory path",
        });
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(NativeError::InvalidRelativePath {
            source: source.to_string(),
            value: raw.to_string(),
            reason: "`..` parent traversal is not allowed in BROADSWORD_SDK_PREFIX",
        });
    }
    Ok(normalize_lexical(path).unwrap_or_else(|| path.to_path_buf()))
}

fn probe_sdk_prefix_dir(
    prefix: &Path,
    source: &str,
    lib: NativeLib,
) -> Result<Option<PathBuf>, NativeError> {
    if lib == NativeLib::Base || !prefix.is_dir() {
        return Ok(None);
    }
    for sdk_sub in lib.target_sdk_subdirs() {
        if dir_or_symlink_present(&prefix.join(sdk_sub)) {
            return resolve_under_root(prefix, source, sdk_sub).map(Some);
        }
    }
    let pkg_sub = lib.pkg_subdir();
    if !pkg_sub.is_empty() && dir_or_symlink_present(&prefix.join(pkg_sub)) {
        return resolve_under_root(prefix, source, pkg_sub).map(Some);
    }
    Ok(None)
}

fn resolve_sdk_prefix_with_env<F>(
    lib: NativeLib,
    env_fn: &mut F,
) -> Result<Option<PathBuf>, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    if lib == NativeLib::Base {
        return Ok(None);
    }
    if let Some(raw) = env_fn(BROADSWORD_SDK_PREFIX_ENV)
        && !raw.trim().is_empty()
    {
        let prefix = validate_absolute_prefix(BROADSWORD_SDK_PREFIX_ENV, &raw)?;
        return probe_sdk_prefix_dir(&prefix, BROADSWORD_SDK_PREFIX_ENV, lib);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if let Some(home) = env_fn("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() && !trimmed.contains('\0') {
            let home_path = Path::new(trimmed);
            if home_path.is_absolute()
                && !home_path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                let default_prefix = home_path
                    .join(".local")
                    .join("share")
                    .join("broadsword-sdk");
                if default_prefix.is_dir() {
                    return probe_sdk_prefix_dir(
                        &default_prefix,
                        "$HOME/.local/share/broadsword-sdk",
                        lib,
                    );
                }
            }
        }
    }
    Ok(None)
}

fn resolve_under_native_root(raw_root: &str, lib: NativeLib) -> Result<PathBuf, NativeError> {
    let trimmed = raw_root.trim();
    if trimmed.is_empty() {
        return Err(NativeError::InvalidRelativePath {
            source: FORGE_NATIVE_ROOT_ENV.to_string(),
            value: raw_root.to_string(),
            reason: "FORGE_NATIVE_ROOT must not be empty",
        });
    }
    if trimmed.contains('\0') {
        return Err(NativeError::InvalidRelativePath {
            source: FORGE_NATIVE_ROOT_ENV.to_string(),
            value: raw_root.to_string(),
            reason: "FORGE_NATIVE_ROOT must not contain NUL bytes",
        });
    }
    let root_path = Path::new(trimmed);
    let anchored_root = if root_path.is_relative() {
        std::env::current_dir()
            .map_err(|e| NativeError::Io {
                path: root_path.to_path_buf(),
                message: e.to_string(),
            })?
            .join(root_path)
    } else {
        root_path.to_path_buf()
    };
    let norm_root = normalize_lexical(&anchored_root).unwrap_or(anchored_root);

    if lib == NativeLib::Base {
        let nested = norm_root.join("shared").join("native");
        if dir_or_symlink_present(&nested) {
            return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, "shared/native");
        }
        return Ok(norm_root);
    }

    let pkg_sub = lib.pkg_subdir();
    let manifest_rel = lib.manifest_rel_dir();
    if dir_or_symlink_present(&norm_root.join(pkg_sub)) {
        return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, pkg_sub);
    }
    if dir_or_symlink_present(&norm_root.join("shared").join("native").join(pkg_sub)) {
        return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, manifest_rel);
    }
    for sdk_sub in lib.target_sdk_subdirs() {
        if dir_or_symlink_present(&norm_root.join(sdk_sub)) {
            return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, sdk_sub);
        }
        let nested_rel = format!("shared/native/{sdk_sub}");
        if dir_or_symlink_present(&norm_root.join("shared").join("native").join(sdk_sub)) {
            return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, &nested_rel);
        }
    }
    if dir_or_symlink_present(&norm_root.join("shared").join("native")) {
        return resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, manifest_rel);
    }
    resolve_under_root(&norm_root, FORGE_NATIVE_ROOT_ENV, pkg_sub)
}

fn resolve_env_override_under_root<F>(
    root: &Path,
    lib: NativeLib,
    env_fn: &mut F,
) -> Result<Option<PathBuf>, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    let env_name = lib.env_var();
    if let Some(val) = env_fn(env_name)
        && !val.is_empty()
    {
        return resolve_under_root(root, env_name, &val).map(Some);
    }
    let compat_name = lib.compat_env_var();
    if let Some(val) = env_fn(compat_name)
        && !val.is_empty()
    {
        return resolve_under_root(root, compat_name, &val).map(Some);
    }
    if let Some(native_root) = env_fn(FORGE_NATIVE_ROOT_ENV)
        && !native_root.trim().is_empty()
    {
        return resolve_under_native_root(&native_root, lib).map(Some);
    }
    Ok(None)
}

/// Resolve `lib` walking up from `start_dir` (env override -> `FORGE_NATIVE_ROOT` -> `forge.toml`).
pub fn resolve_from_dir(lib: NativeLib, start_dir: &Path) -> Result<PathBuf, NativeError> {
    resolve_with_env(lib, start_dir, |var| std::env::var(var).ok())
}

/// Resolve `lib` walking up from `start_dir` using a custom environment lookup closure.
pub fn resolve_with_env<F>(
    lib: NativeLib,
    start_dir: &Path,
    mut env_fn: F,
) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    match NativeLocator::discover_with_env(start_dir, &mut env_fn) {
        Ok(loc) => loc.resolve_with_env(lib, env_fn),
        Err(NativeError::ConfigNotFound {
            start_dir: anchored,
        }) => {
            if let Some(resolved) = resolve_env_override_under_root(&anchored, lib, &mut env_fn)? {
                return Ok(resolved);
            }
            if let Some(sdk_dir) = resolve_sdk_prefix_with_env(lib, &mut env_fn)? {
                return Ok(sdk_dir);
            }
            Err(NativeError::ConfigNotFound {
                start_dir: anchored,
            })
        }
        Err(other) => Err(other),
    }
}

/// Resolve `lib` walking up from `std::env::current_dir()`.
pub fn resolve_current_dir(lib: NativeLib) -> Result<PathBuf, NativeError> {
    let cwd = std::env::current_dir().map_err(|e| NativeError::Io {
        path: PathBuf::from("."),
        message: e.to_string(),
    })?;
    resolve_from_dir(lib, &cwd)
}

/// Prefer a packaged `forge.toml` above the executable so a relocated application
/// cannot silently reuse its build tree. Without one, try the manifest directory,
/// working directory and finally the executable's optional harness configuration.
/// Environment overrides still apply within the selected root.
pub fn resolve_from_manifest_or_cwd(
    lib: NativeLib,
    manifest_dir: Option<&str>,
) -> Result<PathBuf, NativeError> {
    resolve_from_manifest_or_cwd_with_env(lib, manifest_dir, |var| std::env::var(var).ok())
}

fn resolve_from_manifest_or_cwd_with_env<F>(
    lib: NativeLib,
    manifest_dir: Option<&str>,
    mut env_fn: F,
) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    if let Some(parent) = exe_dir {
        // A shared build directory may sit under a separate harness. Only a
        // Forge config takes priority, including its missing or invalid keys.
        match NativeLocator::discover_with_env(parent, |_| None) {
            Ok(locator) => return locator.resolve_with_env(lib, env_fn),
            Err(NativeError::ConfigNotFound { .. }) => {}
            Err(err) => return Err(err),
        }
    }
    let mut candidates = Vec::new();
    if let Some(dir) = manifest_dir
        && !dir.trim().is_empty()
    {
        let p = Path::new(dir);
        if p.exists() {
            candidates.push(p.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    if let Some(parent) = exe_dir {
        candidates.push(parent.to_path_buf());
    }

    let mut last_err: Option<NativeError> = None;
    for start in &candidates {
        match resolve_with_env(lib, start, &mut env_fn) {
            Ok(resolved) => return Ok(resolved),
            Err(err @ NativeError::ConfigNotFound { .. })
            | Err(err @ NativeError::MissingKey { .. }) => {
                last_err = Some(err);
            }
            Err(other) => return Err(other),
        }
    }

    Err(last_err.unwrap_or_else(|| NativeError::ConfigNotFound {
        start_dir: PathBuf::from("."),
    }))
}

fn validate_bridge_id(bridge_id: &str) -> Result<&str, NativeError> {
    let trimmed = bridge_id.trim();
    if trimmed.is_empty()
        || trimmed != bridge_id
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(NativeError::InvalidRelativePath {
            source: "bridge_id".to_string(),
            value: bridge_id.to_string(),
            reason: "bridge id must be a single safe directory name",
        });
    }
    let mut comps = Path::new(trimmed).components();
    if !matches!(comps.next(), Some(Component::Normal(_))) || comps.next().is_some() {
        return Err(NativeError::InvalidRelativePath {
            source: "bridge_id".to_string(),
            value: bridge_id.to_string(),
            reason: "bridge id must be a single normal path component",
        });
    }
    Ok(trimmed)
}

fn discover_root_for_bridge_override<F>(
    manifest_dir: Option<&str>,
    env_fn: &mut F,
) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    if let Some(parent) = exe_dir {
        match NativeLocator::discover_with_env(parent, |_| None) {
            Ok(locator) => return Ok(locator.root().to_path_buf()),
            Err(NativeError::ConfigNotFound { .. }) => {}
            Err(err) => return Err(err),
        }
    }
    let mut starts = Vec::new();
    if let Some(dir) = manifest_dir
        && !dir.trim().is_empty()
    {
        let p = Path::new(dir);
        if p.exists() {
            starts.push(p.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    if let Some(parent) = exe_dir {
        starts.push(parent.to_path_buf());
    }
    let mut last_err: Option<NativeError> = None;
    for start in &starts {
        match NativeLocator::discover_with_env(start, &mut *env_fn) {
            Ok(locator) => return Ok(locator.root().to_path_buf()),
            Err(err @ NativeError::ConfigNotFound { .. }) => last_err = Some(err),
            Err(other) => return Err(other),
        }
    }
    Err(last_err.unwrap_or_else(|| NativeError::ConfigNotFound {
        start_dir: PathBuf::from("."),
    }))
}

/// Resolve a sidecar C/C++ bridge directory (`<native_root>/bridges/<bridge_id>`), with an
/// optional Forge-relative environment variable override (e.g. `FORGE_OCCT_BRIDGE_DIR`).
///
/// Resolution order (all paths strictly validated and confined against traversal/symlink escape):
/// 1. Explicit `override_env` when non-empty, resolved relative to the discovered `forge.toml` root.
/// 2. `<sdk_root>/../bridges/<bridge_id>` beside the resolved SDK package (follows staged
///    `shared/native` and relocated native roots).
/// 3. `<native_base>/bridges/<bridge_id>` via `NativeLib::Base` when `sdk_root` came from an
///    external read-only SDK prefix (such as `BROADSWORD_SDK_PREFIX` or
///    `$HOME/.local/share/broadsword-sdk`) that does not contain a sidecar `bridges/` directory.
pub fn resolve_bridge_dir(
    sdk_root: &Path,
    bridge_id: &str,
    override_env: Option<&str>,
    manifest_dir: Option<&str>,
) -> Result<PathBuf, NativeError> {
    resolve_bridge_dir_with_env(sdk_root, bridge_id, override_env, manifest_dir, |var| {
        std::env::var(var).ok()
    })
}

/// Same as [`resolve_bridge_dir`], using a caller-supplied environment lookup function.
pub fn resolve_bridge_dir_with_env<F>(
    sdk_root: &Path,
    bridge_id: &str,
    override_env: Option<&str>,
    manifest_dir: Option<&str>,
    mut env_fn: F,
) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    let id = validate_bridge_id(bridge_id)?;
    let rel_bridge = format!("{BRIDGES_SUBDIR}/{id}");

    if let Some(env_name) = override_env
        && let Some(raw) = env_fn(env_name)
        && !raw.is_empty()
    {
        let root = discover_root_for_bridge_override(manifest_dir, &mut env_fn)?;
        return resolve_under_root(&root, env_name, &raw);
    }

    let beside = match sdk_root.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(native_parent) => {
            let candidate = resolve_under_root(native_parent, "bridge dir", &rel_bridge)?;
            if candidate.is_dir() {
                return Ok(candidate);
            }
            Some(candidate)
        }
        None => None,
    };

    match resolve_from_manifest_or_cwd_with_env(NativeLib::Base, manifest_dir, &mut env_fn) {
        Ok(base) => {
            let workspace_bridge = resolve_under_root(&base, "bridge dir", &rel_bridge)?;
            if workspace_bridge.is_dir() || beside.is_none() {
                return Ok(workspace_bridge);
            }
        }
        Err(NativeError::ConfigNotFound { .. } | NativeError::MissingKey { .. }) => {}
        Err(other) => return Err(other),
    }

    beside.ok_or_else(|| NativeError::InvalidRelativePath {
        source: "sdk_root".to_string(),
        value: sdk_root.display().to_string(),
        reason: "SDK root has no parent directory for sidecar bridge lookup",
    })
}

/// Resolve a safe scratch/temp directory without requiring `broadsword.toml`:
/// `FORGE_SCRATCH_DIR` -> `BROADSWORD_SCRATCH_DIR` -> `forge.toml` (`scratch_dir`) ->
/// `CARGO_TARGET_TMPDIR` -> `std::env::temp_dir().join("forge-scratch")`.
pub fn resolve_scratch_dir(start_dir: Option<&Path>) -> PathBuf {
    resolve_scratch_dir_with_env(start_dir, |var| std::env::var(var).ok())
}

/// Same as [`resolve_scratch_dir`], using a caller-supplied environment lookup function.
pub fn resolve_scratch_dir_with_env<F>(start_dir: Option<&Path>, mut env_fn: F) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    for var in [FORGE_SCRATCH_DIR_ENV, HARNESS_SCRATCH_DIR_ENV] {
        if let Some(val) = env_fn(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.contains('\0') {
                let p = PathBuf::from(trimmed);
                if p.is_absolute() {
                    return p;
                }
                if let Ok(rel) = validate_relative_path(var, trimmed) {
                    let base = start_dir
                        .map(Path::to_path_buf)
                        .or_else(|| std::env::current_dir().ok())
                        .unwrap_or_else(std::env::temp_dir);
                    return base.join(rel);
                }
            }
        }
    }

    let probe_dir = start_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    if let Some(dir) = probe_dir
        && let Ok(loc) = NativeLocator::discover_with_env(&dir, &mut env_fn)
        && let Ok(scratch) = loc.resolve_config_key("scratch_dir")
    {
        return scratch;
    }

    if let Some(tmpdir) = env_fn("CARGO_TARGET_TMPDIR") {
        let trimmed = tmpdir.trim();
        if !trimmed.is_empty() && !trimmed.contains('\0') {
            return PathBuf::from(trimmed);
        }
    }

    std::env::temp_dir().join("forge-scratch")
}

/// Pinned FFmpeg major.minor release (`9.1` / `n9.1`).
pub const FFMPEG_PINNED_MAJOR_MINOR: &str = "9.1";

/// Why an `ffmpeg -version` / `ffprobe -version` output is not the pinned LGPL build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfmpegVersionError {
    /// The reported release is not the pinned 9.1 (`9.10` is another release).
    UnpinnedVersion(String),
    /// The build enables GPL or nonfree components.
    GplOrNonfree,
}

impl std::fmt::Display for FfmpegVersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnpinnedVersion(v) => write!(
                f,
                "ffmpeg version '{v}' does not match pinned {FFMPEG_PINNED_MAJOR_MINOR} / n{FFMPEG_PINNED_MAJOR_MINOR}"
            ),
            Self::GplOrNonfree => {
                f.write_str("refusing ffmpeg binary built with --enable-gpl or --enable-nonfree")
            }
        }
    }
}

impl std::error::Error for FfmpegVersionError {}

/// Validates raw `ffmpeg -version` or `ffprobe -version` stdout for the pinned 9.1 release and
/// the zero-GPL/nonfree policy. Builds report `9.1`, `9.1.x`, `n9.1` or `n9.1-<suffix>`;
/// `9.10` and `9.11` are other releases and are rejected. Returns the version without a leading `n`.
pub fn validate_ffmpeg_version_output(stdout: &str) -> Result<String, FfmpegVersionError> {
    let first_line = stdout.lines().next().unwrap_or("").trim();
    let raw_version = first_line.split_whitespace().nth(2).unwrap_or("unknown");
    let normalized = raw_version.strip_prefix('n').unwrap_or(raw_version);
    let pinned = normalized
        .strip_prefix(FFMPEG_PINNED_MAJOR_MINOR)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()));
    if !pinned {
        return Err(FfmpegVersionError::UnpinnedVersion(raw_version.to_string()));
    }
    if stdout.contains("--enable-gpl") || stdout.contains("--enable-nonfree") {
        return Err(FfmpegVersionError::GplOrNonfree);
    }
    Ok(normalized.to_string())
}

#[cfg(test)]
mod ffmpeg_version_tests {
    use super::*;

    #[test]
    fn pinned_9_1_builds_are_accepted_and_9_10_is_rejected() {
        for ok in [
            "ffprobe version 9.1 Copyright",
            "ffmpeg version n9.1-15-gf808c539ae Copyright",
            "ffmpeg version 9.1.1 Copyright",
            "ffmpeg version n9.1 Copyright",
        ] {
            assert!(validate_ffmpeg_version_output(ok).is_ok(), "{ok}");
        }
        for bad in [
            "ffprobe version 9.10 Copyright",
            "ffmpeg version n9.10-1 Copyright",
            "ffmpeg version 9.11 Copyright",
            "ffmpeg version 7.1.6-0ubuntu0.24.04.1 Copyright",
            "ffmpeg version",
        ] {
            assert!(
                matches!(
                    validate_ffmpeg_version_output(bad),
                    Err(FfmpegVersionError::UnpinnedVersion(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(
            validate_ffmpeg_version_output(
                "ffmpeg version n9.1-15 Copyright\nconfiguration: --enable-gpl"
            ),
            Err(FfmpegVersionError::GplOrNonfree)
        );
    }
}
