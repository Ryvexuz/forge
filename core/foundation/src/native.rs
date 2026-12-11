//! Zero-dependency native-library path locator for Broadsword (`broadsword.toml` + env overrides).
//!
//! Resolves relative native dependency paths from `BROADSWORD_*_DIR` environment overrides
//! (when non-empty) or from flat `key = "value"` entries in `broadsword.toml` discovered by
//! walking up from a start directory (`CARGO_MANIFEST_DIR` or `current_dir`).

use core::fmt;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const CONFIG_FILE: &str = "broadsword.toml";

/// Supported native-library directory keys in `broadsword.toml` and environment overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeLib {
    /// Base native directory (`BROADSWORD_NATIVE_DIR` / `native_dir`).
    Base,
    /// LGPL FFmpeg (`BROADSWORD_FFMPEG_DIR` / `native_ffmpeg_dir`).
    Ffmpeg,
    /// OpenColorIO (`BROADSWORD_OCIO_DIR` / `native_ocio_dir`).
    Ocio,
    /// CLAP audio plugin SDK (`BROADSWORD_CLAP_DIR` / `native_clap_dir`).
    Clap,
    /// LLDB DAP debugger (`BROADSWORD_LLDB_DAP_DIR` / `native_lldb_dap_dir`).
    LldbDap,
    /// OpenCASCADE Technology (`BROADSWORD_OCCT_DIR` / `native_occt_dir`).
    Occt,
    /// PROJ + GDAL (`BROADSWORD_PROJ_GDAL_DIR` / `native_proj_gdal_dir`).
    ProjGdal,
    /// OpenUSD fixtures (`BROADSWORD_USD_FIXTURES_DIR` / `native_usd_fixtures_dir`).
    UsdFixtures,
    /// Optional headless Pixar OpenUSD C++ SDK (`BROADSWORD_OPENUSD_DIR` / `native_openusd_dir`).
    OpenUsd,
    /// Optional Intel Open Image Denoise SDK (`BROADSWORD_OIDN_DIR` / `native_oidn_dir`).
    Oidn,
    /// Optional Intel Embree ray-tracing SDK (`BROADSWORD_EMBREE_DIR` / `native_embree_dir`).
    Embree,
}

impl NativeLib {
    pub const ALL: [Self; 11] = [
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
        Self::Embree,
    ];

    #[inline]
    pub const fn env_var(self) -> &'static str {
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
            Self::Embree => "BROADSWORD_EMBREE_DIR",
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
            Self::Embree => "native_embree_dir",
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
                "could not locate {CONFIG_FILE} walking up from {}",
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

/// Loaded `broadsword.toml` native-path configuration anchored at `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLocator {
    root: PathBuf,
    config_path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl NativeLocator {
    /// Discover `broadsword.toml` by walking up from `start_dir` and parse its flat string entries.
    pub fn discover(start_dir: &Path) -> Result<Self, NativeError> {
        let config_path = find_config(start_dir)?;
        Self::from_config_file(&config_path)
    }

    /// Load from an explicit `broadsword.toml` file path.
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

    /// Resolve a `NativeLib` using `std::env::var` overrides (when non-empty) or `broadsword.toml`.
    pub fn resolve(&self, lib: NativeLib) -> Result<PathBuf, NativeError> {
        self.resolve_with_env(lib, |var| std::env::var(var).ok())
    }

    /// Resolve a `NativeLib` using a caller-supplied environment lookup function.
    pub fn resolve_with_env<F>(&self, lib: NativeLib, mut env_fn: F) -> Result<PathBuf, NativeError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let env_name = lib.env_var();
        if let Some(val) = env_fn(env_name) {
            if !val.is_empty() {
                return resolve_under_root(&self.root, env_name, &val);
            }
        }
        self.resolve_config_key(lib.config_key())
    }

    /// Resolve an arbitrary flat `key = "value"` relative path from `broadsword.toml` under `root`.
    pub fn resolve_config_key(&self, key: &str) -> Result<PathBuf, NativeError> {
        let raw = self.entries.get(key).ok_or_else(|| NativeError::MissingKey {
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

/// Walk up from `start_dir` (anchoring relative paths to `current_dir`) to find the workspace
/// `broadsword.toml`, skipping crate-local `[crate]` metadata manifests.
pub fn find_config(start_dir: &Path) -> Result<PathBuf, NativeError> {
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
    Err(NativeError::ConfigNotFound {
        start_dir: anchored,
    })
}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quote = !in_quote,
            '#' if !in_quote => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Parse flat `key = "value"` string entries (allowing `#` comments and integer settings).
pub fn parse_flat_toml(
    text: &str,
    config_path: &Path,
) -> Result<BTreeMap<String, String>, NativeError> {
    let mut map = BTreeMap::new();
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
        if let Some(rest) = val.strip_prefix('"') {
            let quoted = rest
                .strip_suffix('"')
                .ok_or_else(|| NativeError::InvalidConfigSyntax {
                    config_path: config_path.to_path_buf(),
                    line: line_no,
                    detail: "unterminated string literal".to_string(),
                })?;
            map.insert(key.to_string(), quoted.to_string());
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
            if probe.exists() {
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

/// Resolve `lib` walking up from `start_dir` (env override when non-empty, else `broadsword.toml`).
pub fn resolve_from_dir(lib: NativeLib, start_dir: &Path) -> Result<PathBuf, NativeError> {
    NativeLocator::discover(start_dir)?.resolve(lib)
}

/// Resolve `lib` walking up from `start_dir` using a custom environment lookup closure.
pub fn resolve_with_env<F>(
    lib: NativeLib,
    start_dir: &Path,
    env_fn: F,
) -> Result<PathBuf, NativeError>
where
    F: FnMut(&str) -> Option<String>,
{
    NativeLocator::discover(start_dir)?.resolve_with_env(lib, env_fn)
}

/// Resolve `lib` walking up from `std::env::current_dir()`.
pub fn resolve_current_dir(lib: NativeLib) -> Result<PathBuf, NativeError> {
    let cwd = std::env::current_dir().map_err(|e| NativeError::Io {
        path: PathBuf::from("."),
        message: e.to_string(),
    })?;
    resolve_from_dir(lib, &cwd)
}

/// Resolve `lib` walking up from `manifest_dir` (typically `option_env!("CARGO_MANIFEST_DIR")`)
/// when `Some` and non-empty, otherwise from `std::env::current_dir()`.
pub fn resolve_from_manifest_or_cwd(
    lib: NativeLib,
    manifest_dir: Option<&str>,
) -> Result<PathBuf, NativeError> {
    match manifest_dir {
        Some(dir) if !dir.trim().is_empty() => resolve_from_dir(lib, Path::new(dir)),
        _ => resolve_current_dir(lib),
    }
}
