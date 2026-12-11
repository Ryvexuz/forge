use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::error::CamError;

pub const INITIAL_MAX_CONFIG_BYTES: usize = 65536;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_config_bytes",
    "max_input_bytes",
    "max_output_bytes",
    "max_root_search_levels",
    "max_toolpath_moves",
    "max_grid_cells",
    "artifact_subdir",
    "canonical_unit",
    "seed",
    "backplot_cell_mm",
    "gouge_tol_mm",
    "length_tol_mm",
];

#[derive(Debug, Clone, PartialEq)]
pub struct CamConfig {
    pub max_config_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_root_search_levels: usize,
    pub max_toolpath_moves: usize,
    pub max_grid_cells: usize,
    pub artifact_subdir: String,
    pub canonical_unit: String,
    pub seed: u64,
    pub backplot_cell_mm: f64,
    pub gouge_tol_mm: f64,
    pub length_tol_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrchestrationRootConfig {
    root: String,
    scratch_dir: String,
    projects_dir: String,
    worktrees_dir: String,
}

impl CamConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, CamError> {
        let meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| CamError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        let text = read_bounded_utf8(&path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, CamError> {
        if input.is_empty() {
            return Err(CamError::invalid_settings("empty configuration"));
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(CamError::resource_limit(format!(
                "configuration {} bytes exceeds limit {INITIAL_MAX_CONFIG_BYTES}",
                input.len()
            )));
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
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: TOML tables are unsupported"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: expected `key = value`"
                )));
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: unknown key `{key}`"
                )));
            }
            if kv.contains_key(key) {
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: duplicate key `{key}`"
                )));
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: missing value for `{key}`"
                )));
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(CamError::invalid_settings(format!(
                    "line {line_num}: unsupported TOML value construct for `{key}`"
                )));
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(CamError::invalid_settings(format!(
                    "missing required setting `{required}`"
                )));
            }
        }

        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        if input.len() > max_config_bytes {
            return Err(CamError::resource_limit(format!(
                "configuration {} bytes exceeds max_config_bytes={max_config_bytes}",
                input.len()
            )));
        }
        let max_input_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_input_bytes")?, "max_input_bytes")?;
        let max_output_bytes =
            parse_positive_u64(get_unquoted(&kv, "max_output_bytes")?, "max_output_bytes")?;
        let max_root_search_levels = parse_positive_usize(
            get_unquoted(&kv, "max_root_search_levels")?,
            "max_root_search_levels",
        )?;
        let max_toolpath_moves = parse_positive_usize(
            get_unquoted(&kv, "max_toolpath_moves")?,
            "max_toolpath_moves",
        )?;
        let max_grid_cells =
            parse_positive_usize(get_unquoted(&kv, "max_grid_cells")?, "max_grid_cells")?;

        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let canonical_unit =
            parse_quoted_str(kv.get("canonical_unit").unwrap(), "canonical_unit")?;
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let backplot_cell_mm = parse_quoted_pos_f64(&kv, "backplot_cell_mm")?;
        let gouge_tol_mm = parse_quoted_tol(&kv, "gouge_tol_mm")?;
        let length_tol_mm = parse_quoted_tol(&kv, "length_tol_mm")?;

        let cfg = Self {
            max_config_bytes,
            max_input_bytes,
            max_output_bytes,
            max_root_search_levels,
            max_toolpath_moves,
            max_grid_cells,
            artifact_subdir,
            canonical_unit,
            seed,
            backplot_cell_mm,
            gouge_tol_mm,
            length_tol_mm,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), CamError> {
        if self.max_config_bytes == 0
            || self.max_input_bytes == 0
            || self.max_output_bytes == 0
            || self.max_root_search_levels == 0
            || self.max_toolpath_moves == 0
            || self.max_grid_cells == 0
            || self.seed == 0
        {
            return Err(CamError::invalid_settings(
                "all resource limits and seed must be > 0",
            ));
        }
        let _ = validate_relative_path(&self.artifact_subdir)?;
        if self.canonical_unit != "mm" {
            return Err(CamError::invalid_settings(format!(
                "canonical_unit must be `mm`, got `{}`",
                self.canonical_unit
            )));
        }
        validate_physical_f64("backplot_cell_mm", self.backplot_cell_mm, 1e-4, 100.0)?;
        validate_physical_f64("gouge_tol_mm", self.gouge_tol_mm, 1e-6, 1.0)?;
        validate_physical_f64("length_tol_mm", self.length_tol_mm, 1e-6, 10.0)?;
        Ok(())
    }
}

pub fn discover_broadsword_scratch_dir(
    crate_dir: &Path,
    max_levels: usize,
) -> Result<PathBuf, CamError> {
    for var in ["FORGE_SCRATCH_DIR", "BROADSWORD_SCRATCH_DIR"] {
        if let Ok(env_val) = std::env::var(var) {
            let trimmed = env_val.trim();
            if trimmed.is_empty() || trimmed.contains('\0') {
                return Err(CamError::unsafe_path(
                    env_val,
                    "scratch dir env var is empty or contains NUL",
                ));
            }
            let p = PathBuf::from(trimmed);
            ensure_safe_dir(&p)?;
            return Ok(p);
        }
    }

    if max_levels == 0 {
        return Err(CamError::invalid_settings(
            "max_root_search_levels must be >= 1",
        ));
    }

    let crate_meta = fs::symlink_metadata(crate_dir)
        .map_err(|err| CamError::io(crate_dir.display().to_string(), err))?;
    check_no_reparse_point(crate_dir, &crate_meta)?;
    let canon_crate = fs::canonicalize(crate_dir)
        .map_err(|err| CamError::io(crate_dir.display().to_string(), err))?;

    let allow_harness =
        std::env::var("FORGE_ALLOW_HARNESS_CONFIG").as_deref() == Ok("1");
    let candidates = if allow_harness {
        &["forge.toml", "broadsword.toml"][..]
    } else {
        &["forge.toml"][..]
    };

    let mut cur_opt: Option<&Path> = Some(canon_crate.as_path());
    for _level in 0..=max_levels {
        let Some(cur) = cur_opt else {
            break;
        };
        let cur_meta = fs::symlink_metadata(cur)
            .map_err(|err| CamError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(cur, &cur_meta)?;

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
                        let root_meta = fs::symlink_metadata(&root_dir)
                            .map_err(|err| CamError::io(root_dir.display().to_string(), err))?;
                        check_no_reparse_point(&root_dir, &root_meta)?;
                        let canon_root = fs::canonicalize(&root_dir)
                            .map_err(|err| CamError::io(root_dir.display().to_string(), err))?;
                        if !canon_crate.starts_with(&canon_root) {
                            return Err(CamError::unsafe_path(
                                crate_dir.display().to_string(),
                                "crate_dir is outside orchestration root",
                            ));
                        }

                        let projects_path = root_dir.join(&orch.projects_dir);
                        let worktrees_path = root_dir.join(&orch.worktrees_dir);
                        let in_projects =
                            is_strictly_contained_dir(&canon_crate, &projects_path, &canon_root)?;
                        let in_worktrees =
                            is_strictly_contained_dir(&canon_crate, &worktrees_path, &canon_root)?;
                        if !in_projects && !in_worktrees {
                            return Err(CamError::unsafe_path(
                                crate_dir.display().to_string(),
                                format!(
                                    "crate_dir is not contained under `{}` or `{}`",
                                    orch.projects_dir, orch.worktrees_dir
                                ),
                            ));
                        }

                        let scratch_path = root_dir.join(&orch.scratch_dir);
                        ensure_safe_dir(&scratch_path)?;
                        let canon_scratch = fs::canonicalize(&scratch_path)
                            .map_err(|err| CamError::io(scratch_path.display().to_string(), err))?;
                        if !canon_scratch.starts_with(&canon_root) {
                            return Err(CamError::unsafe_path(
                                scratch_path.display().to_string(),
                                "scratch_dir escapes root",
                            ));
                        }
                        return Ok(scratch_path);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(CamError::io(candidate.display().to_string(), e)),
            }
        }
        cur_opt = cur.parent();
    }

    let fallback = std::env::var_os("CARGO_TARGET_TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("forge-scratch"));
    ensure_safe_dir(&fallback)?;
    Ok(fallback)
}

pub fn write_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    data: &[u8],
    max_bytes: u64,
) -> Result<PathBuf, CamError> {
    if max_bytes == 0 {
        return Err(CamError::resource_limit("max_bytes must be > 0"));
    }
    if (data.len() as u64) > max_bytes {
        return Err(CamError::resource_limit(format!(
            "artifact {} bytes exceeds max_bytes={max_bytes}",
            data.len()
        )));
    }
    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    let scratch_meta = fs::symlink_metadata(scratch_root)
        .map_err(|err| CamError::io(scratch_root.display().to_string(), err))?;
    check_no_reparse_point(scratch_root, &scratch_meta)?;
    if !scratch_meta.is_dir() {
        return Err(CamError::unsafe_path(
            scratch_root.display().to_string(),
            "scratch_root is not a directory",
        ));
    }
    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| CamError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    let mut dir_comps: Vec<_> = subdir_rel.components().collect();
    let file_comps: Vec<_> = file_rel.components().collect();
    if file_comps.is_empty() {
        return Err(CamError::unsafe_path(filename, "empty filename"));
    }
    dir_comps.extend_from_slice(&file_comps[..file_comps.len() - 1]);

    for comp in dir_comps {
        cur.push(comp.as_os_str());
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                check_no_reparse_point(&cur, &meta)?;
                if !meta.is_dir() {
                    return Err(CamError::unsafe_path(
                        cur.display().to_string(),
                        "expected directory path component",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur)
                    .map_err(|err| CamError::io(cur.display().to_string(), err))?;
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|err| CamError::io(cur.display().to_string(), err))?;
                check_no_reparse_point(&cur, &meta)?;
            }
            Err(e) => return Err(CamError::io(cur.display().to_string(), e)),
        }
        let canon_cur = fs::canonicalize(&cur)
            .map_err(|err| CamError::io(cur.display().to_string(), err))?;
        if !canon_cur.starts_with(&canon_scratch) {
            return Err(CamError::unsafe_path(
                cur.display().to_string(),
                "directory escapes scratch_root",
            ));
        }
    }

    let target = cur.join(file_comps[file_comps.len() - 1].as_os_str());
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            check_no_reparse_point(&target, &meta)?;
            if meta.is_dir() {
                return Err(CamError::unsafe_path(
                    target.display().to_string(),
                    "target artifact path is a directory",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(CamError::io(target.display().to_string(), e)),
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target)
        .map_err(|err| CamError::io(target.display().to_string(), err))?;
    file.write_all(data)
        .map_err(|err| CamError::io(target.display().to_string(), err))?;
    file.flush()
        .map_err(|err| CamError::io(target.display().to_string(), err))?;

    let canon_target = fs::canonicalize(&target)
        .map_err(|err| CamError::io(target.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(CamError::unsafe_path(
            target.display().to_string(),
            "artifact escaped scratch_root",
        ));
    }

    Ok(target)
}

pub fn read_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    max_bytes: usize,
) -> Result<String, CamError> {
    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    let scratch_meta = fs::symlink_metadata(scratch_root)
        .map_err(|err| CamError::io(scratch_root.display().to_string(), err))?;
    check_no_reparse_point(scratch_root, &scratch_meta)?;
    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| CamError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components().chain(file_rel.components()) {
        cur.push(comp.as_os_str());
        let meta = fs::symlink_metadata(&cur)
            .map_err(|err| CamError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(&cur, &meta)?;
    }

    let canon_target = fs::canonicalize(&cur)
        .map_err(|err| CamError::io(cur.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(CamError::unsafe_path(
            cur.display().to_string(),
            "artifact path escapes scratch_root",
        ));
    }

    read_bounded_utf8(&cur, max_bytes)
}

fn ensure_safe_dir(dir: &Path) -> Result<(), CamError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            check_no_reparse_point(dir, &meta)?;
            if !meta.is_dir() {
                return Err(CamError::unsafe_path(
                    dir.display().to_string(),
                    "path exists and is not a directory",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|err| CamError::io(dir.display().to_string(), err))?;
            let meta = fs::symlink_metadata(dir)
                .map_err(|err| CamError::io(dir.display().to_string(), err))?;
            check_no_reparse_point(dir, &meta)?;
            Ok(())
        }
        Err(e) => Err(CamError::io(dir.display().to_string(), e)),
    }
}

fn validate_relative_path(rel: &str) -> Result<&Path, CamError> {
    if rel.is_empty() {
        return Err(CamError::unsafe_path(rel, "empty relative path"));
    }
    if rel.contains('\0') {
        return Err(CamError::unsafe_path(rel, "NUL byte in path"));
    }
    if rel.starts_with('/') {
        return Err(CamError::unsafe_path(rel, "leading `/` forbidden"));
    }
    if rel.contains('\\') {
        return Err(CamError::unsafe_path(
            rel,
            "backslash `\\` forbidden in relative path",
        ));
    }
    if rel.contains(':') {
        return Err(CamError::unsafe_path(
            rel,
            "drive letter / colon forbidden in relative path",
        ));
    }
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(CamError::unsafe_path(
                rel,
                "empty path segment (trailing or doubled `/`)",
            ));
        }
        if segment == "." || segment == ".." {
            return Err(CamError::unsafe_path(
                rel,
                format!("forbidden `{segment}` path traversal segment"),
            ));
        }
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(CamError::unsafe_path(rel, "absolute path forbidden"));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(CamError::unsafe_path(
                    rel,
                    "non-normal path component forbidden",
                ));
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

fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), CamError> {
    if is_reparse_point(meta) {
        return Err(CamError::unsafe_path(
            path.display().to_string(),
            "symlink or junction forbidden",
        ));
    }
    Ok(())
}

fn is_strictly_contained_dir(
    canon_crate: &Path,
    container: &Path,
    canon_root: &Path,
) -> Result<bool, CamError> {
    match fs::symlink_metadata(container) {
        Ok(meta) => {
            check_no_reparse_point(container, &meta)?;
            if !meta.is_dir() {
                return Ok(false);
            }
            let canon_container = fs::canonicalize(container)
                .map_err(|err| CamError::io(container.display().to_string(), err))?;
            if !canon_container.starts_with(canon_root) {
                return Err(CadErrorLike::unsafe_container(container));
            }
            Ok(canon_crate.starts_with(&canon_container) && canon_crate != canon_container)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CamError::io(container.display().to_string(), e)),
    }
}

struct CadErrorLike;
impl CadErrorLike {
    fn unsafe_container(container: &Path) -> CamError {
        CamError::unsafe_path(container.display().to_string(), "container escapes root")
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, CamError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| CamError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| CamError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| CamError::io(path.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(CamError::resource_limit(format!(
            "`{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| CamError::invalid_settings(format!("`{}` is not valid UTF-8", path.display())))
}

fn parse_orchestration_root_toml(
    input: &str,
) -> Result<Option<OrchestrationRootConfig>, CamError> {
    if input.is_empty() {
        return Err(CamError::invalid_settings("empty broadsword.toml"));
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(CamError::resource_limit(format!(
            "orchestration broadsword.toml {} bytes exceeds {INITIAL_MAX_CONFIG_BYTES}",
            input.len()
        )));
    }
    for (byte_idx, ch) in input.char_indices() {
        if matches!(ch, '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return Err(CamError::invalid_settings(format!(
                "disallowed line separator U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err(CamError::invalid_settings(format!(
                "bare CR without LF at byte {idx}"
            )));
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
            return Err(CamError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: expected `key = value`"
            )));
        };
        let key = trim_ascii_ws(raw_key);
        validate_toml_key(key, line_num)?;
        if !seen_keys.insert(key.to_string()) {
            return Err(CamError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: duplicate key `{key}`"
            )));
        }
        let val = trim_ascii_ws(raw_val);
        if val.is_empty() {
            return Err(CamError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: empty value for `{key}`"
            )));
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
        _ => Err(CamError::invalid_settings(
            "incomplete orchestration broadsword.toml: must provide root, scratch_dir, projects_dir, worktrees_dir",
        )),
    }
}

fn reject_non_lf_line_breaks(input: &str) -> Result<(), CamError> {
    for (byte_idx, ch) in input.char_indices() {
        if matches!(
            ch,
            '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(CamError::invalid_settings(format!(
                "disallowed non-LF line break U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    Ok(())
}

fn split_comment_outside_quotes(line: &str, line_num: usize) -> Result<&str, CamError> {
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
        return Err(CamError::invalid_settings(format!(
            "line {line_num}: unterminated string literal"
        )));
    }
    Ok(line)
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), CamError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(CamError::invalid_settings(format!(
            "line {line_num}: invalid TOML key `{key}`"
        )));
    }
    Ok(())
}

fn get_unquoted<'a>(kv: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, CamError> {
    let raw = kv
        .get(key)
        .ok_or_else(|| CamError::invalid_settings(format!("missing `{key}`")))?;
    if raw.starts_with('"') {
        return Err(CamError::invalid_settings(format!(
            "`{key}` must be an unquoted integer, got `{raw}`"
        )));
    }
    Ok(raw.as_str())
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, CamError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CamError::invalid_settings(format!(
            "invalid unsigned integer `{raw}` for `{field}`"
        )));
    }
    let v = raw.parse::<usize>().map_err(|_| {
        CamError::invalid_settings(format!("integer `{raw}` out of range for `{field}`"))
    })?;
    if v == 0 {
        return Err(CamError::invalid_settings(format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, CamError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CamError::invalid_settings(format!(
            "invalid unsigned integer `{raw}` for `{field}`"
        )));
    }
    let v = raw.parse::<u64>().map_err(|_| {
        CamError::invalid_settings(format!("integer `{raw}` out of range for `{field}`"))
    })?;
    if v == 0 {
        return Err(CamError::invalid_settings(format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, CamError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(CamError::invalid_settings(format!(
            "`{field}` must be a double-quoted string, got `{raw}`"
        )));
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
                    return Err(CamError::invalid_settings(format!(
                        "unsupported escape `\\{other}` in `{field}`"
                    )));
                }
                None => {
                    return Err(CamError::invalid_settings(format!(
                        "trailing backslash in `{field}`"
                    )));
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(CamError::invalid_settings(format!(
                "invalid character in `{field}` string"
            )));
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_quoted_pos_f64(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, CamError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    if v <= 0.0 {
        return Err(CamError::invalid_settings(format!(
            "{key}={v} must be > 0"
        )));
    }
    Ok(v)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, CamError> {
    let v = parse_quoted_pos_f64(kv, key)?;
    if v > 1.0 {
        return Err(CamError::invalid_settings(format!(
            "tolerance {key}={v} must be <= 1.0"
        )));
    }
    Ok(v)
}

fn parse_strict_f64(s: &str, field: &str) -> Result<f64, CamError> {
    if s.is_empty() {
        return Err(CamError::invalid_settings(format!(
            "empty float literal for `{field}`"
        )));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(CamError::non_finite(format!(
            "non-finite numeric literal `{s}` for `{field}`"
        )));
    }
    validate_decimal_grammar(s, field)?;
    let v: f64 = s.parse().map_err(|_| {
        CamError::invalid_settings(format!("invalid float `{s}` for `{field}`"))
    })?;
    if !v.is_finite() {
        return Err(CamError::non_finite(format!(
            "overflowing float `{s}` for `{field}`"
        )));
    }
    if v == 0.0 {
        let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(CamError::invalid_settings(format!(
                "underflowing non-zero float `{s}` rejected for `{field}`"
            )));
        }
        return Ok(0.0);
    }
    if v.abs() < f64::MIN_POSITIVE {
        return Err(CamError::invalid_settings(format!(
            "subnormal float `{s}` ({v}) rejected for `{field}`"
        )));
    }
    Ok(v)
}

fn validate_decimal_grammar(s: &str, field: &str) -> Result<(), CamError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] == b'+' || bytes[i] == b'-' {
        return Err(CamError::invalid_settings(format!(
            "invalid sign in `{s}` for `{field}`"
        )));
    }
    let mut digits_before = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits_before += 1;
        i += 1;
    }
    let mut digits_after = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits_after += 1;
            i += 1;
        }
    }
    if digits_before == 0 && digits_after == 0 {
        return Err(CamError::invalid_settings(format!(
            "invalid mantissa `{s}` for `{field}`"
        )));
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
            return Err(CamError::invalid_settings(format!(
                "invalid exponent in `{s}` for `{field}`"
            )));
        }
    }
    if i != bytes.len() {
        return Err(CamError::invalid_settings(format!(
            "unexpected trailing character in `{s}` for `{field}`"
        )));
    }
    Ok(())
}

fn validate_physical_f64(
    field: &str,
    val: f64,
    min_val: f64,
    max_val: f64,
) -> Result<(), CamError> {
    if !val.is_finite() {
        return Err(CamError::non_finite(format!("{field} must be finite")));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(CamError::invalid_settings(format!(
            "subnormal {field} ({val}) rejected"
        )));
    }
    if val < min_val || val > max_val {
        return Err(CamError::invalid_settings(format!(
            "{field}={val} outside [{min_val}, {max_val}]"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_broadsword_toml_loads() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg = CamConfig::load_from_crate_dir(&crate_dir).expect("broadsword.toml should load");
        assert_eq!(cfg.canonical_unit, "mm");
        assert_eq!(cfg.artifact_subdir, "node313-cam");
        assert_eq!(cfg.backplot_cell_mm, 0.25);
        assert_eq!(cfg.gouge_tol_mm, 0.05);
        assert_eq!(cfg.length_tol_mm, 0.35);
    }

    #[test]
    fn reject_crlf_unknown_key_and_traversal() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
        let crlf = raw.replace('\n', "\r\n");
        assert!(matches!(
            CamConfig::parse_strict_toml(&crlf),
            Err(CamError::InvalidSettings { .. })
        ));
        let mut extra = raw;
        extra.push_str("\nunknown_key = 1\n");
        assert!(matches!(
            CamConfig::parse_strict_toml(&extra),
            Err(CamError::InvalidSettings { .. })
        ));
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("C:bad").is_err());
        assert!(validate_relative_path("a\\b").is_err());
        assert!(validate_relative_path("/abs").is_err());
    }
}
