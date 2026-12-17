use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::error::AsmError;

pub const INITIAL_MAX_CONFIG_BYTES: usize = 65536;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_config_bytes",
    "max_input_bytes",
    "max_output_bytes",
    "max_root_search_levels",
    "max_parts",
    "max_mates",
    "max_solver_iterations",
    "max_dxf_entities",
    "artifact_subdir",
    "canonical_unit",
    "seed",
    "residual_tol",
    "rank_tol",
    "length_tol_mm",
    "angle_tol_rad",
];

#[derive(Debug, Clone, PartialEq)]
pub struct AsmConfig {
    pub max_config_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_root_search_levels: usize,
    pub max_parts: usize,
    pub max_mates: usize,
    pub max_solver_iterations: usize,
    pub max_dxf_entities: usize,
    pub artifact_subdir: String,
    pub canonical_unit: String,
    pub seed: u64,
    pub residual_tol: f64,
    pub rank_tol: f64,
    pub length_tol_mm: f64,
    pub angle_tol_rad: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrchestrationRootConfig {
    root: String,
    scratch_dir: String,
    projects_dir: String,
    worktrees_dir: String,
}

impl AsmConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, AsmError> {
        let meta = fs::symlink_metadata(crate_dir).map_err(|source| AsmError::Io {
            path: crate_dir.display().to_string(),
            source,
        })?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        let text = read_bounded_utf8(&path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, AsmError> {
        if input.is_empty() {
            return Err(AsmError::InvalidSettings {
                detail: "empty configuration".to_string(),
            });
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(AsmError::ResourceLimit {
                context: format!(
                    "configuration {} bytes exceeds limit {INITIAL_MAX_CONFIG_BYTES}",
                    input.len()
                ),
            });
        }
        reject_non_lf_line_breaks(input)?;

        let mut kv: BTreeMap<String, String> = BTreeMap::new();
        for (idx, raw_line) in input.split('\n').enumerate() {
            let line_num = idx + 1;
            let stripped = split_comment_outside_quotes(raw_line, line_num)?;
            let trimmed = trim_ascii_ws(stripped);
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') {
                return Err(AsmError::InvalidSettings {
                    detail: format!("line {line_num}: TOML tables are unsupported"),
                });
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(AsmError::InvalidSettings {
                    detail: format!("line {line_num}: expected `key = value`"),
                });
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(AsmError::InvalidSettings {
                    detail: format!("line {line_num}: unknown key `{key}`"),
                });
            }
            if kv.contains_key(key) {
                return Err(AsmError::InvalidSettings {
                    detail: format!("line {line_num}: duplicate key `{key}`"),
                });
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(AsmError::InvalidSettings {
                    detail: format!("line {line_num}: missing value for `{key}`"),
                });
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(AsmError::InvalidSettings {
                    detail: format!(
                        "line {line_num}: unsupported TOML value construct for `{key}`"
                    ),
                });
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(AsmError::InvalidSettings {
                    detail: format!("missing required setting `{required}`"),
                });
            }
        }

        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        if input.len() > max_config_bytes {
            return Err(AsmError::ResourceLimit {
                context: format!(
                    "configuration {} bytes exceeds max_config_bytes={max_config_bytes}",
                    input.len()
                ),
            });
        }
        let max_input_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_input_bytes")?, "max_input_bytes")?;
        let max_output_bytes =
            parse_positive_u64(get_unquoted(&kv, "max_output_bytes")?, "max_output_bytes")?;
        let max_root_search_levels = parse_positive_usize(
            get_unquoted(&kv, "max_root_search_levels")?,
            "max_root_search_levels",
        )?;
        let max_parts = parse_positive_usize(get_unquoted(&kv, "max_parts")?, "max_parts")?;
        let max_mates = parse_positive_usize(get_unquoted(&kv, "max_mates")?, "max_mates")?;
        let max_solver_iterations = parse_positive_usize(
            get_unquoted(&kv, "max_solver_iterations")?,
            "max_solver_iterations",
        )?;
        let max_dxf_entities =
            parse_positive_usize(get_unquoted(&kv, "max_dxf_entities")?, "max_dxf_entities")?;

        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let canonical_unit = parse_quoted_str(kv.get("canonical_unit").unwrap(), "canonical_unit")?;
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let residual_tol = parse_quoted_tol(&kv, "residual_tol")?;
        let rank_tol = parse_quoted_tol(&kv, "rank_tol")?;
        let length_tol_mm = parse_quoted_tol(&kv, "length_tol_mm")?;
        let angle_tol_rad = parse_quoted_tol(&kv, "angle_tol_rad")?;

        let cfg = Self {
            max_config_bytes,
            max_input_bytes,
            max_output_bytes,
            max_root_search_levels,
            max_parts,
            max_mates,
            max_solver_iterations,
            max_dxf_entities,
            artifact_subdir,
            canonical_unit,
            seed,
            residual_tol,
            rank_tol,
            length_tol_mm,
            angle_tol_rad,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        if self.max_config_bytes == 0
            || self.max_input_bytes == 0
            || self.max_output_bytes == 0
            || self.max_root_search_levels == 0
            || self.max_parts == 0
            || self.max_mates == 0
            || self.max_solver_iterations == 0
            || self.max_dxf_entities == 0
            || self.seed == 0
        {
            return Err(AsmError::InvalidSettings {
                detail: "all resource limits and seed must be > 0".to_string(),
            });
        }
        let _ = validate_relative_path(&self.artifact_subdir)?;
        if self.canonical_unit != "mm" {
            return Err(AsmError::InvalidSettings {
                detail: format!("canonical_unit must be `mm`, got `{}`", self.canonical_unit),
            });
        }
        validate_tol("residual_tol", self.residual_tol)?;
        if self.residual_tol > 1e-6 {
            return Err(AsmError::InvalidSettings {
                detail: format!("residual_tol={} must be <= 1e-6", self.residual_tol),
            });
        }
        validate_tol("rank_tol", self.rank_tol)?;
        validate_tol("length_tol_mm", self.length_tol_mm)?;
        validate_tol("angle_tol_rad", self.angle_tol_rad)?;
        Ok(())
    }
}

pub fn discover_broadsword_scratch_dir(
    crate_dir: &Path,
    max_levels: usize,
) -> Result<PathBuf, AsmError> {
    if let Some(env_val) =
        std::env::var_os("FORGE_SCRATCH_DIR").or_else(|| std::env::var_os("BROADSWORD_SCRATCH_DIR"))
    {
        if env_val.is_empty() {
            return Err(AsmError::InvalidSettings {
                detail: "scratch dir env var is set but empty".to_string(),
            });
        }
        let env_path = PathBuf::from(&env_val);
        ensure_safe_existing_or_creatable_dir(&env_path)?;
        return Ok(env_path);
    }

    if max_levels == 0 {
        return Err(AsmError::InvalidSettings {
            detail: "max_root_search_levels must be >= 1".to_string(),
        });
    }
    let crate_meta = fs::symlink_metadata(crate_dir).map_err(|source| AsmError::Io {
        path: crate_dir.display().to_string(),
        source,
    })?;
    check_no_reparse_point(crate_dir, &crate_meta)?;
    let canon_crate = fs::canonicalize(crate_dir).map_err(|source| AsmError::Io {
        path: crate_dir.display().to_string(),
        source,
    })?;

    let allow_harness =
        std::env::var(foundation::native::FORGE_ALLOW_HARNESS_CONFIG_ENV).as_deref() == Ok("1");
    let mut cur_opt: Option<&Path> = Some(canon_crate.as_path());
    for _level in 0..=max_levels {
        let Some(cur) = cur_opt else {
            break;
        };
        let cur_meta = fs::symlink_metadata(cur).map_err(|source| AsmError::Io {
            path: cur.display().to_string(),
            source,
        })?;
        check_no_reparse_point(cur, &cur_meta)?;

        let candidates = if allow_harness {
            &["forge.toml", "broadsword.toml"][..]
        } else {
            &["forge.toml"][..]
        };
        for fname in candidates {
            let candidate = cur.join(fname);
            match fs::symlink_metadata(&candidate) {
                Ok(meta) => {
                    check_no_reparse_point(&candidate, &meta)?;
                    let text = read_bounded_utf8(&candidate, INITIAL_MAX_CONFIG_BYTES)?;
                    if let Some(orch) = parse_orchestration_root_toml(&text)? {
                        let root_dir = if orch.root == "." {
                            cur.to_path_buf()
                        } else {
                            cur.join(&orch.root)
                        };
                        let root_meta =
                            fs::symlink_metadata(&root_dir).map_err(|source| AsmError::Io {
                                path: root_dir.display().to_string(),
                                source,
                            })?;
                        check_no_reparse_point(&root_dir, &root_meta)?;
                        let canon_root =
                            fs::canonicalize(&root_dir).map_err(|source| AsmError::Io {
                                path: root_dir.display().to_string(),
                                source,
                            })?;
                        if !canon_crate.starts_with(&canon_root) {
                            return Err(AsmError::UnsafePath {
                                path: crate_dir.display().to_string(),
                                reason: "crate_dir is outside orchestration root".to_string(),
                            });
                        }

                        let projects_path = root_dir.join(&orch.projects_dir);
                        let worktrees_path = root_dir.join(&orch.worktrees_dir);
                        let in_projects =
                            is_strictly_contained_dir(&canon_crate, &projects_path, &canon_root)?;
                        let in_worktrees =
                            is_strictly_contained_dir(&canon_crate, &worktrees_path, &canon_root)?;
                        if !in_projects && !in_worktrees {
                            return Err(AsmError::UnsafePath {
                                path: crate_dir.display().to_string(),
                                reason: format!(
                                    "crate_dir is not contained under `{}` or `{}`",
                                    orch.projects_dir, orch.worktrees_dir
                                ),
                            });
                        }

                        let scratch_path = root_dir.join(&orch.scratch_dir);
                        ensure_safe_existing_or_creatable_dir(&scratch_path)?;
                        let canon_scratch =
                            fs::canonicalize(&scratch_path).map_err(|source| AsmError::Io {
                                path: scratch_path.display().to_string(),
                                source,
                            })?;
                        if !canon_scratch.starts_with(&canon_root) {
                            return Err(AsmError::UnsafePath {
                                path: scratch_path.display().to_string(),
                                reason: "scratch_dir escapes root".to_string(),
                            });
                        }

                        return Ok(scratch_path);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(AsmError::Io {
                        path: candidate.display().to_string(),
                        source,
                    });
                }
            }
        }
        cur_opt = cur.parent();
    }

    let fallback = foundation::native::resolve_scratch_dir(Some(crate_dir));
    ensure_safe_existing_or_creatable_dir(&fallback)?;
    Ok(fallback)
}

pub fn write_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    data: &[u8],
    max_bytes: u64,
) -> Result<PathBuf, AsmError> {
    if max_bytes == 0 {
        return Err(AsmError::ResourceLimit {
            context: "max_output_bytes must be > 0".to_string(),
        });
    }
    if (data.len() as u64) > max_bytes {
        return Err(AsmError::ResourceLimit {
            context: format!(
                "artifact output {} bytes exceeds max_output_bytes={max_bytes}",
                data.len()
            ),
        });
    }

    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    ensure_safe_existing_or_creatable_dir(scratch_root)?;
    let canon_scratch = fs::canonicalize(scratch_root).map_err(|source| AsmError::Io {
        path: scratch_root.display().to_string(),
        source,
    })?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components() {
        cur.push(comp.as_os_str());
        ensure_safe_child_dir(&cur, &canon_scratch)?;
    }

    let file_comps: Vec<_> = file_rel.components().collect();
    if file_comps.is_empty() {
        return Err(AsmError::UnsafePath {
            path: filename.to_string(),
            reason: "empty filename".to_string(),
        });
    }
    for comp in &file_comps[..file_comps.len() - 1] {
        cur.push(comp.as_os_str());
        ensure_safe_child_dir(&cur, &canon_scratch)?;
    }

    let target = cur.join(file_comps[file_comps.len() - 1].as_os_str());
    if let Ok(meta) = fs::symlink_metadata(&target) {
        check_no_reparse_point(&target, &meta)?;
        if meta.is_dir() {
            return Err(AsmError::UnsafePath {
                path: target.display().to_string(),
                reason: "target artifact path is a directory".to_string(),
            });
        }
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target)
        .map_err(|source| AsmError::Io {
            path: target.display().to_string(),
            source,
        })?;
    file.write_all(data).map_err(|source| AsmError::Io {
        path: target.display().to_string(),
        source,
    })?;
    file.flush().map_err(|source| AsmError::Io {
        path: target.display().to_string(),
        source,
    })?;

    let post_meta = fs::symlink_metadata(&target).map_err(|source| AsmError::Io {
        path: target.display().to_string(),
        source,
    })?;
    check_no_reparse_point(&target, &post_meta)?;
    let canon_target = fs::canonicalize(&target).map_err(|source| AsmError::Io {
        path: target.display().to_string(),
        source,
    })?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(AsmError::UnsafePath {
            path: target.display().to_string(),
            reason: "target artifact escaped scratch_root".to_string(),
        });
    }

    Ok(target)
}

pub fn read_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    max_bytes: usize,
) -> Result<String, AsmError> {
    if max_bytes == 0 {
        return Err(AsmError::ResourceLimit {
            context: "max_bytes must be > 0".to_string(),
        });
    }
    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    let root_meta = fs::symlink_metadata(scratch_root).map_err(|source| AsmError::Io {
        path: scratch_root.display().to_string(),
        source,
    })?;
    check_no_reparse_point(scratch_root, &root_meta)?;
    if !root_meta.is_dir() {
        return Err(AsmError::UnsafePath {
            path: scratch_root.display().to_string(),
            reason: "scratch_root is not a directory".to_string(),
        });
    }
    let canon_scratch = fs::canonicalize(scratch_root).map_err(|source| AsmError::Io {
        path: scratch_root.display().to_string(),
        source,
    })?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components().chain(file_rel.components()) {
        cur.push(comp.as_os_str());
        let meta = fs::symlink_metadata(&cur).map_err(|source| AsmError::Io {
            path: cur.display().to_string(),
            source,
        })?;
        check_no_reparse_point(&cur, &meta)?;
    }
    let canon_target = fs::canonicalize(&cur).map_err(|source| AsmError::Io {
        path: cur.display().to_string(),
        source,
    })?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(AsmError::UnsafePath {
            path: cur.display().to_string(),
            reason: "artifact path escapes scratch_root".to_string(),
        });
    }

    read_bounded_utf8(&cur, max_bytes)
}

fn ensure_safe_existing_or_creatable_dir(dir: &Path) -> Result<(), AsmError> {
    let mut existing = PathBuf::new();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    for comp in dir.components() {
        existing.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        if !missing.is_empty() {
            missing.push(comp.as_os_str().to_os_string());
            continue;
        }
        match fs::symlink_metadata(&existing) {
            Ok(meta) => {
                check_no_reparse_point(&existing, &meta)?;
                if !meta.is_dir() {
                    return Err(AsmError::UnsafePath {
                        path: existing.display().to_string(),
                        reason: "path component is not a directory".to_string(),
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                existing.pop();
                missing.push(comp.as_os_str().to_os_string());
            }
            Err(source) => {
                return Err(AsmError::Io {
                    path: existing.display().to_string(),
                    source,
                });
            }
        }
    }
    for part in missing {
        existing.push(part);
        match fs::create_dir(&existing) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(AsmError::Io {
                    path: existing.display().to_string(),
                    source,
                });
            }
        }
        let meta = fs::symlink_metadata(&existing).map_err(|source| AsmError::Io {
            path: existing.display().to_string(),
            source,
        })?;
        check_no_reparse_point(&existing, &meta)?;
        if !meta.is_dir() {
            return Err(AsmError::UnsafePath {
                path: existing.display().to_string(),
                reason: "created path is not a directory".to_string(),
            });
        }
    }
    Ok(())
}

fn ensure_safe_child_dir(cur: &Path, canon_root: &Path) -> Result<(), AsmError> {
    match fs::symlink_metadata(cur) {
        Ok(meta) => {
            check_no_reparse_point(cur, &meta)?;
            if !meta.is_dir() {
                return Err(AsmError::UnsafePath {
                    path: cur.display().to_string(),
                    reason: "expected directory component".to_string(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match fs::create_dir(cur) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(AsmError::Io {
                        path: cur.display().to_string(),
                        source,
                    });
                }
            }
            let meta = fs::symlink_metadata(cur).map_err(|source| AsmError::Io {
                path: cur.display().to_string(),
                source,
            })?;
            check_no_reparse_point(cur, &meta)?;
        }
        Err(source) => {
            return Err(AsmError::Io {
                path: cur.display().to_string(),
                source,
            });
        }
    }
    let canon_cur = fs::canonicalize(cur).map_err(|source| AsmError::Io {
        path: cur.display().to_string(),
        source,
    })?;
    if !canon_cur.starts_with(canon_root) {
        return Err(AsmError::UnsafePath {
            path: cur.display().to_string(),
            reason: "directory component escaped scratch_root".to_string(),
        });
    }
    Ok(())
}

fn is_strictly_contained_dir(
    canon_crate: &Path,
    container: &Path,
    canon_root: &Path,
) -> Result<bool, AsmError> {
    match fs::symlink_metadata(container) {
        Ok(meta) => {
            check_no_reparse_point(container, &meta)?;
            if !meta.is_dir() {
                return Ok(false);
            }
            let canon_container = fs::canonicalize(container).map_err(|source| AsmError::Io {
                path: container.display().to_string(),
                source,
            })?;
            if !canon_container.starts_with(canon_root) {
                return Err(AsmError::UnsafePath {
                    path: container.display().to_string(),
                    reason: "container escapes root".to_string(),
                });
            }
            Ok(canon_crate.starts_with(&canon_container) && canon_crate != canon_container)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(AsmError::Io {
            path: container.display().to_string(),
            source,
        }),
    }
}

pub fn validate_relative_path(rel: &str) -> Result<&Path, AsmError> {
    if rel.is_empty() {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "empty relative path".to_string(),
        });
    }
    if rel.contains('\0') {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "NUL byte in path".to_string(),
        });
    }
    if rel.starts_with('/') {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "leading `/` forbidden".to_string(),
        });
    }
    if rel.contains('\\') {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "backslash `\\` forbidden in relative path".to_string(),
        });
    }
    if rel.contains(':') {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "drive letter / colon forbidden in relative path".to_string(),
        });
    }
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(AsmError::UnsafePath {
                path: rel.to_string(),
                reason: "empty path segment (trailing or doubled `/`)".to_string(),
            });
        }
        if segment == "." || segment == ".." {
            return Err(AsmError::UnsafePath {
                path: rel.to_string(),
                reason: format!("forbidden `{segment}` path traversal segment"),
            });
        }
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(AsmError::UnsafePath {
            path: rel.to_string(),
            reason: "absolute path forbidden".to_string(),
        });
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(AsmError::UnsafePath {
                    path: rel.to_string(),
                    reason: "non-normal path component forbidden".to_string(),
                });
            }
        }
    }
    Ok(path)
}

#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), AsmError> {
    if is_reparse_point(meta) {
        return Err(AsmError::UnsafePath {
            path: path.display().to_string(),
            reason: "symlink or junction forbidden".to_string(),
        });
    }
    Ok(())
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, AsmError> {
    let meta = fs::symlink_metadata(path).map_err(|source| AsmError::Io {
        path: path.display().to_string(),
        source,
    })?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|source| AsmError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|source| AsmError::Io {
            path: path.display().to_string(),
            source,
        })?;
    if bytes.len() > max_bytes {
        return Err(AsmError::ResourceLimit {
            context: format!("`{}` exceeds {max_bytes} bytes", path.display()),
        });
    }
    String::from_utf8(bytes).map_err(|_| AsmError::InvalidSettings {
        detail: format!("`{}` is not valid UTF-8", path.display()),
    })
}

fn parse_orchestration_root_toml(input: &str) -> Result<Option<OrchestrationRootConfig>, AsmError> {
    if input.is_empty() {
        return Err(AsmError::InvalidSettings {
            detail: "empty broadsword.toml".to_string(),
        });
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(AsmError::ResourceLimit {
            context: format!(
                "orchestration broadsword.toml {} bytes exceeds {INITIAL_MAX_CONFIG_BYTES}",
                input.len()
            ),
        });
    }
    for (byte_idx, ch) in input.char_indices() {
        if matches!(ch, '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return Err(AsmError::InvalidSettings {
                detail: format!(
                    "disallowed line separator U+{:04X} at byte {byte_idx}",
                    ch as u32
                ),
            });
        }
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err(AsmError::InvalidSettings {
                detail: format!("bare CR without LF at byte {idx}"),
            });
        }
    }

    let mut seen_keys = BTreeSet::new();
    let mut root_val: Option<String> = None;
    let mut scratch_val: Option<String> = None;
    let mut projects_val: Option<String> = None;
    let mut worktrees_val: Option<String> = None;

    for (idx, raw_line_cr) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let raw_line = raw_line_cr.strip_suffix('\r').unwrap_or(raw_line_cr);
        let stripped = split_comment_outside_quotes(raw_line, line_num)?;
        let trimmed = trim_ascii_ws(stripped);
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(AsmError::InvalidSettings {
                detail: format!(
                    "orchestration broadsword.toml line {line_num}: expected `key = value`"
                ),
            });
        };
        let key = trim_ascii_ws(raw_key);
        validate_toml_key(key, line_num)?;
        if !seen_keys.insert(key.to_string()) {
            return Err(AsmError::InvalidSettings {
                detail: format!(
                    "orchestration broadsword.toml line {line_num}: duplicate key `{key}`"
                ),
            });
        }
        let val = trim_ascii_ws(raw_val);
        if val.is_empty() {
            return Err(AsmError::InvalidSettings {
                detail: format!(
                    "orchestration broadsword.toml line {line_num}: empty value for `{key}`"
                ),
            });
        }
        match key {
            "root" => root_val = Some(parse_quoted_str(val, "root")?),
            "scratch_dir" => scratch_val = Some(parse_quoted_str(val, "scratch_dir")?),
            "projects_dir" => projects_val = Some(parse_quoted_str(val, "projects_dir")?),
            "worktrees_dir" => worktrees_val = Some(parse_quoted_str(val, "worktrees_dir")?),
            _ => {}
        }
    }

    let present_count = [
        root_val.is_some(),
        scratch_val.is_some(),
        projects_val.is_some(),
        worktrees_val.is_some(),
    ]
    .into_iter()
    .filter(|&b| b)
    .count();

    match present_count {
        0 => Ok(None),
        4 => {
            let root = root_val.unwrap();
            let scratch_dir = scratch_val.unwrap();
            let projects_dir = projects_val.unwrap();
            let worktrees_dir = worktrees_val.unwrap();
            if root != "." {
                let _ = validate_relative_path(&root)?;
            }
            let _ = validate_relative_path(&scratch_dir)?;
            let _ = validate_relative_path(&projects_dir)?;
            let _ = validate_relative_path(&worktrees_dir)?;
            Ok(Some(OrchestrationRootConfig {
                root,
                scratch_dir,
                projects_dir,
                worktrees_dir,
            }))
        }
        _ => Err(AsmError::InvalidSettings {
            detail: "incomplete orchestration broadsword.toml: must provide root, scratch_dir, projects_dir, worktrees_dir".to_string(),
        }),
    }
}

fn reject_non_lf_line_breaks(input: &str) -> Result<(), AsmError> {
    for (byte_idx, ch) in input.char_indices() {
        if matches!(
            ch,
            '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(AsmError::InvalidSettings {
                detail: format!(
                    "disallowed non-LF line break U+{:04X} at byte {byte_idx}",
                    ch as u32
                ),
            });
        }
    }
    Ok(())
}

fn split_comment_outside_quotes(line: &str, line_num: usize) -> Result<&str, AsmError> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return Ok(&line[..idx]);
        }
    }
    if in_quotes || escaped {
        return Err(AsmError::InvalidSettings {
            detail: format!("line {line_num}: unterminated string literal"),
        });
    }
    Ok(line)
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), AsmError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(AsmError::InvalidSettings {
            detail: format!("line {line_num}: invalid TOML key `{key}`"),
        });
    }
    Ok(())
}

fn get_unquoted<'a>(kv: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, AsmError> {
    let raw = kv.get(key).ok_or_else(|| AsmError::InvalidSettings {
        detail: format!("missing `{key}`"),
    })?;
    if raw.starts_with('"') {
        return Err(AsmError::InvalidSettings {
            detail: format!("`{key}` must be an unquoted integer, got `{raw}`"),
        });
    }
    Ok(raw.as_str())
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, AsmError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AsmError::InvalidSettings {
            detail: format!("invalid unsigned integer `{raw}` for `{field}`"),
        });
    }
    let v = raw
        .parse::<usize>()
        .map_err(|_| AsmError::InvalidSettings {
            detail: format!("integer `{raw}` out of range for `{field}`"),
        })?;
    if v == 0 {
        return Err(AsmError::InvalidSettings {
            detail: format!("{field} must be > 0"),
        });
    }
    Ok(v)
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, AsmError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AsmError::InvalidSettings {
            detail: format!("invalid unsigned integer `{raw}` for `{field}`"),
        });
    }
    let v = raw.parse::<u64>().map_err(|_| AsmError::InvalidSettings {
        detail: format!("integer `{raw}` out of range for `{field}`"),
    })?;
    if v == 0 {
        return Err(AsmError::InvalidSettings {
            detail: format!("{field} must be > 0"),
        });
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, AsmError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(AsmError::InvalidSettings {
            detail: format!("`{field}` must be a double-quoted string, got `{raw}`"),
        });
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    return Err(AsmError::InvalidSettings {
                        detail: format!("unsupported escape `\\{other}` in `{field}`"),
                    });
                }
                None => {
                    return Err(AsmError::InvalidSettings {
                        detail: format!("trailing backslash in `{field}`"),
                    });
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(AsmError::InvalidSettings {
                detail: format!("invalid character in `{field}` string"),
            });
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, AsmError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    validate_tol(key, v)?;
    Ok(v)
}

fn validate_tol(field: &str, v: f64) -> Result<(), AsmError> {
    if !v.is_finite() {
        return Err(AsmError::NonFinite {
            context: format!("{field} must be finite ({v})"),
        });
    }
    if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
        return Err(AsmError::InvalidSettings {
            detail: format!("subnormal {field} ({v}) rejected"),
        });
    }
    if v <= 0.0 || v > 1.0 {
        return Err(AsmError::InvalidSettings {
            detail: format!("tolerance {field}={v} must be in (0.0, 1.0]"),
        });
    }
    Ok(())
}

fn parse_strict_f64(s: &str, field: &str) -> Result<f64, AsmError> {
    if s.is_empty() {
        return Err(AsmError::InvalidSettings {
            detail: format!("empty float literal for `{field}`"),
        });
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(AsmError::NonFinite {
            context: format!("non-finite numeric literal `{s}` for `{field}`"),
        });
    }
    validate_decimal_grammar(s, field)?;
    let v: f64 = s.parse().map_err(|_| AsmError::InvalidSettings {
        detail: format!("invalid float `{s}` for `{field}`"),
    })?;
    if !v.is_finite() {
        return Err(AsmError::NonFinite {
            context: format!("overflowing float `{s}` for `{field}`"),
        });
    }
    if v == 0.0 {
        let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(AsmError::InvalidSettings {
                detail: format!("underflowing non-zero float `{s}` rejected for `{field}`"),
            });
        }
        return Ok(0.0);
    }
    if v.abs() < f64::MIN_POSITIVE {
        return Err(AsmError::InvalidSettings {
            detail: format!("subnormal float `{s}` ({v}) rejected for `{field}`"),
        });
    }
    Ok(v)
}

fn validate_decimal_grammar(s: &str, field: &str) -> Result<(), AsmError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] == b'+' || bytes[i] == b'-' {
        return Err(AsmError::InvalidSettings {
            detail: format!("invalid numeric syntax `{s}` for `{field}`"),
        });
    }
    let mut digits_before_dot = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits_before_dot += 1;
        i += 1;
    }
    let mut digits_after_dot = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits_after_dot += 1;
            i += 1;
        }
    }
    if digits_before_dot == 0 && digits_after_dot == 0 {
        return Err(AsmError::InvalidSettings {
            detail: format!("invalid mantissa `{s}` for `{field}`"),
        });
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp_digits += 1;
            i += 1;
        }
        if exp_digits == 0 {
            return Err(AsmError::InvalidSettings {
                detail: format!("invalid exponent in `{s}` for `{field}`"),
            });
        }
    }
    if i != bytes.len() {
        return Err(AsmError::InvalidSettings {
            detail: format!("unexpected trailing character in `{s}` for `{field}`"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_broadsword_toml_loads_cleanly() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg = AsmConfig::load_from_crate_dir(&crate_dir).expect("broadsword.toml should load");
        assert_eq!(cfg.canonical_unit, "mm");
        assert_eq!(cfg.artifact_subdir, "node312-assemblies");
        assert_eq!(cfg.residual_tol, 1e-6);
        assert_eq!(cfg.rank_tol, 1e-9);
    }

    #[test]
    fn reject_crlf_and_unknown_key() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
        let crlf = raw.replace('\n', "\r\n");
        assert!(matches!(
            AsmConfig::parse_strict_toml(&crlf),
            Err(AsmError::InvalidSettings { .. })
        ));
        let mut extra = raw;
        extra.push_str("\nunknown_key = 1\n");
        assert!(matches!(
            AsmConfig::parse_strict_toml(&extra),
            Err(AsmError::InvalidSettings { .. })
        ));
    }
}
