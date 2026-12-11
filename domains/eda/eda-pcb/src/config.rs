use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::error::EdaError;

pub const INITIAL_MAX_CONFIG_BYTES: usize = 65536;

const REQUIRED_CRATE_KEYS: &[&str] = &[
    "max_config_bytes",
    "max_input_bytes",
    "max_output_bytes",
    "max_root_search_levels",
    "max_components",
    "max_nets",
    "max_grid_nodes",
    "max_ripup_passes",
    "artifact_subdir",
    "canonical_unit",
    "seed",
    "min_trace_width_mm",
    "min_clearance_mm",
    "min_drill_mm",
    "min_annular_ring_mm",
    "coord_tol_mm",
];

#[derive(Debug, Clone, PartialEq)]
pub struct EdaConfig {
    pub max_config_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: u64,
    pub max_root_search_levels: usize,
    pub max_components: usize,
    pub max_nets: usize,
    pub max_grid_nodes: usize,
    pub max_ripup_passes: usize,
    pub artifact_subdir: String,
    pub canonical_unit: String,
    pub seed: u64,
    pub min_trace_width_mm: f64,
    pub min_clearance_mm: f64,
    pub min_drill_mm: f64,
    pub min_annular_ring_mm: f64,
    pub coord_tol_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrchestrationRootConfig {
    root: String,
    scratch_dir: String,
    projects_dir: String,
    worktrees_dir: String,
}

impl EdaConfig {
    pub fn load_from_crate_dir(crate_dir: &Path) -> Result<Self, EdaError> {
        let meta = fs::symlink_metadata(crate_dir)
            .map_err(|err| EdaError::io(crate_dir.display().to_string(), err))?;
        check_no_reparse_point(crate_dir, &meta)?;
        let path = crate_dir.join("broadsword.toml");
        let text = read_bounded_utf8(&path, INITIAL_MAX_CONFIG_BYTES)?;
        Self::parse_strict_toml(&text)
    }

    pub fn parse_strict_toml(input: &str) -> Result<Self, EdaError> {
        if input.is_empty() {
            return Err(EdaError::invalid_settings("empty configuration"));
        }
        if input.len() > INITIAL_MAX_CONFIG_BYTES {
            return Err(EdaError::resource_limit(format!(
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
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: TOML tables are unsupported"
                )));
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: expected `key = value`"
                )));
            };
            let key = trim_ascii_ws(raw_key);
            validate_toml_key(key, line_num)?;
            if !REQUIRED_CRATE_KEYS.contains(&key) {
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: unknown key `{key}`"
                )));
            }
            if kv.contains_key(key) {
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: duplicate key `{key}`"
                )));
            }
            let val = trim_ascii_ws(raw_val);
            if val.is_empty() {
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: missing value for `{key}`"
                )));
            }
            if val.starts_with('[') || val.starts_with('{') || val.starts_with('\'') {
                return Err(EdaError::invalid_settings(format!(
                    "line {line_num}: unsupported TOML value construct for `{key}`"
                )));
            }
            kv.insert(key.to_string(), val.to_string());
        }

        for &required in REQUIRED_CRATE_KEYS {
            if !kv.contains_key(required) {
                return Err(EdaError::invalid_settings(format!(
                    "missing required setting `{required}`"
                )));
            }
        }

        let max_config_bytes =
            parse_positive_usize(get_unquoted(&kv, "max_config_bytes")?, "max_config_bytes")?;
        if input.len() > max_config_bytes {
            return Err(EdaError::resource_limit(format!(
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
        let max_components =
            parse_positive_usize(get_unquoted(&kv, "max_components")?, "max_components")?;
        let max_nets = parse_positive_usize(get_unquoted(&kv, "max_nets")?, "max_nets")?;
        let max_grid_nodes =
            parse_positive_usize(get_unquoted(&kv, "max_grid_nodes")?, "max_grid_nodes")?;
        let max_ripup_passes =
            parse_strict_usize(get_unquoted(&kv, "max_ripup_passes")?, "max_ripup_passes")?;

        let artifact_subdir =
            parse_quoted_str(kv.get("artifact_subdir").unwrap(), "artifact_subdir")?;
        let canonical_unit =
            parse_quoted_str(kv.get("canonical_unit").unwrap(), "canonical_unit")?;
        let seed = parse_positive_u64(get_unquoted(&kv, "seed")?, "seed")?;

        let min_trace_width_mm = parse_quoted_pos_f64(&kv, "min_trace_width_mm")?;
        let min_clearance_mm = parse_quoted_pos_f64(&kv, "min_clearance_mm")?;
        let min_drill_mm = parse_quoted_pos_f64(&kv, "min_drill_mm")?;
        let min_annular_ring_mm = parse_quoted_pos_f64(&kv, "min_annular_ring_mm")?;
        let coord_tol_mm = parse_quoted_tol(&kv, "coord_tol_mm")?;

        let cfg = Self {
            max_config_bytes,
            max_input_bytes,
            max_output_bytes,
            max_root_search_levels,
            max_components,
            max_nets,
            max_grid_nodes,
            max_ripup_passes,
            artifact_subdir,
            canonical_unit,
            seed,
            min_trace_width_mm,
            min_clearance_mm,
            min_drill_mm,
            min_annular_ring_mm,
            coord_tol_mm,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), EdaError> {
        if self.max_config_bytes == 0
            || self.max_input_bytes == 0
            || self.max_output_bytes == 0
            || self.max_root_search_levels == 0
            || self.max_components == 0
            || self.max_nets == 0
            || self.max_grid_nodes == 0
            || self.seed == 0
        {
            return Err(EdaError::invalid_settings(
                "all resource limits and seed must be > 0",
            ));
        }
        let _ = validate_relative_path(&self.artifact_subdir)?;
        if self.canonical_unit != "mm" {
            return Err(EdaError::invalid_settings(format!(
                "canonical_unit must be `mm`, got `{}`",
                self.canonical_unit
            )));
        }
        validate_physical_f64("min_trace_width_mm", self.min_trace_width_mm, 1e-4, 1e3)?;
        validate_physical_f64("min_clearance_mm", self.min_clearance_mm, 1e-4, 1e3)?;
        validate_physical_f64("min_drill_mm", self.min_drill_mm, 1e-4, 1e3)?;
        validate_physical_f64("min_annular_ring_mm", self.min_annular_ring_mm, 1e-4, 1e3)?;
        validate_physical_f64("coord_tol_mm", self.coord_tol_mm, 1e-9, 1.0)?;
        Ok(())
    }
}

pub fn discover_broadsword_scratch_dir(
    crate_dir: &Path,
    max_levels: usize,
) -> Result<PathBuf, EdaError> {
    for var in ["FORGE_SCRATCH_DIR", "BROADSWORD_SCRATCH_DIR"] {
        if let Ok(env_val) = std::env::var(var) {
            let trimmed = env_val.trim();
            if trimmed.is_empty() {
                return Err(EdaError::unsafe_path(
                    "",
                    "scratch dir env var is set but empty",
                ));
            }
            let p = PathBuf::from(trimmed);
            match fs::symlink_metadata(&p) {
                Ok(meta) => {
                    check_no_reparse_point(&p, &meta)?;
                    if !meta.is_dir() {
                        return Err(EdaError::unsafe_path(
                            p.display().to_string(),
                            "scratch dir env var is not a directory",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir_all(&p)
                        .map_err(|err| EdaError::io(p.display().to_string(), err))?;
                    let meta = fs::symlink_metadata(&p)
                        .map_err(|err| EdaError::io(p.display().to_string(), err))?;
                    check_no_reparse_point(&p, &meta)?;
                }
                Err(e) => return Err(EdaError::io(p.display().to_string(), e)),
            }
            return Ok(p);
        }
    }

    if max_levels == 0 {
        return Err(EdaError::invalid_settings(
            "max_root_search_levels must be >= 1",
        ));
    }

    let crate_meta = fs::symlink_metadata(crate_dir)
        .map_err(|err| EdaError::io(crate_dir.display().to_string(), err))?;
    check_no_reparse_point(crate_dir, &crate_meta)?;
    let canon_crate = fs::canonicalize(crate_dir)
        .map_err(|err| EdaError::io(crate_dir.display().to_string(), err))?;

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
            .map_err(|err| EdaError::io(cur.display().to_string(), err))?;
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
                            .map_err(|err| EdaError::io(root_dir.display().to_string(), err))?;
                        check_no_reparse_point(&root_dir, &root_meta)?;
                        let canon_root = fs::canonicalize(&root_dir)
                            .map_err(|err| EdaError::io(root_dir.display().to_string(), err))?;
                        if !canon_crate.starts_with(&canon_root) {
                            return Err(EdaError::unsafe_path(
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
                            return Err(EdaError::unsafe_path(
                                crate_dir.display().to_string(),
                                format!(
                                    "crate_dir is not contained under `{}` or `{}`",
                                    orch.projects_dir, orch.worktrees_dir
                                ),
                            ));
                        }

                        let scratch_path = root_dir.join(&orch.scratch_dir);
                        match fs::symlink_metadata(&scratch_path) {
                            Ok(scratch_meta) => {
                                check_no_reparse_point(&scratch_path, &scratch_meta)?;
                                let canon_scratch = fs::canonicalize(&scratch_path).map_err(|err| {
                                    EdaError::io(scratch_path.display().to_string(), err)
                                })?;
                                if !canon_scratch.starts_with(&canon_root) {
                                    return Err(EdaError::unsafe_path(
                                        scratch_path.display().to_string(),
                                        "scratch_dir escapes root",
                                    ));
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => {
                                return Err(EdaError::io(scratch_path.display().to_string(), e));
                            }
                        }

                        return Ok(scratch_path);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(EdaError::io(candidate.display().to_string(), e)),
            }
        }
        cur_opt = cur.parent();
    }

    let fallback = std::env::var_os("CARGO_TARGET_TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("forge-scratch"));
    fs::create_dir_all(&fallback)
        .map_err(|err| EdaError::io(fallback.display().to_string(), err))?;
    Ok(fallback)
}

pub fn write_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    data: &[u8],
    max_bytes: u64,
) -> Result<PathBuf, EdaError> {
    if max_bytes == 0 || (data.len() as u64) > max_bytes {
        return Err(EdaError::resource_limit(format!(
            "artifact output {} bytes exceeds max_bytes={max_bytes}",
            data.len()
        )));
    }
    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    match fs::symlink_metadata(scratch_root) {
        Ok(meta) => {
            check_no_reparse_point(scratch_root, &meta)?;
            if !meta.is_dir() {
                return Err(EdaError::unsafe_path(
                    scratch_root.display().to_string(),
                    "scratch_root is not a directory",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(scratch_root)
                .map_err(|err| EdaError::io(scratch_root.display().to_string(), err))?;
            let meta = fs::symlink_metadata(scratch_root)
                .map_err(|err| EdaError::io(scratch_root.display().to_string(), err))?;
            check_no_reparse_point(scratch_root, &meta)?;
        }
        Err(e) => return Err(EdaError::io(scratch_root.display().to_string(), e)),
    }

    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| EdaError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components() {
        cur.push(comp.as_os_str());
        ensure_safe_dir_component(&cur, &canon_scratch)?;
    }

    let file_comps: Vec<_> = file_rel.components().collect();
    for comp in &file_comps[..file_comps.len() - 1] {
        cur.push(comp.as_os_str());
        ensure_safe_dir_component(&cur, &canon_scratch)?;
    }

    let target = cur.join(file_comps.last().unwrap().as_os_str());
    if let Ok(meta) = fs::symlink_metadata(&target) {
        check_no_reparse_point(&target, &meta)?;
        if meta.is_dir() {
            return Err(EdaError::unsafe_path(
                target.display().to_string(),
                "target artifact path is a directory",
            ));
        }
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&target)
        .map_err(|err| EdaError::io(target.display().to_string(), err))?;
    file.write_all(data)
        .map_err(|err| EdaError::io(target.display().to_string(), err))?;
    file.flush()
        .map_err(|err| EdaError::io(target.display().to_string(), err))?;

    let meta = fs::symlink_metadata(&target)
        .map_err(|err| EdaError::io(target.display().to_string(), err))?;
    check_no_reparse_point(&target, &meta)?;
    let canon_target = fs::canonicalize(&target)
        .map_err(|err| EdaError::io(target.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(EdaError::unsafe_path(
            target.display().to_string(),
            "artifact path escaped scratch_root",
        ));
    }

    Ok(target)
}

pub fn read_scratch_artifact(
    scratch_root: &Path,
    subdir: &str,
    filename: &str,
    max_bytes: usize,
) -> Result<String, EdaError> {
    let subdir_rel = validate_relative_path(subdir)?;
    let file_rel = validate_relative_path(filename)?;

    let scratch_meta = fs::symlink_metadata(scratch_root)
        .map_err(|err| EdaError::io(scratch_root.display().to_string(), err))?;
    check_no_reparse_point(scratch_root, &scratch_meta)?;
    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| EdaError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components().chain(file_rel.components()) {
        cur.push(comp.as_os_str());
        let meta = fs::symlink_metadata(&cur)
            .map_err(|err| EdaError::io(cur.display().to_string(), err))?;
        check_no_reparse_point(&cur, &meta)?;
    }

    let canon_target = fs::canonicalize(&cur)
        .map_err(|err| EdaError::io(cur.display().to_string(), err))?;
    if !canon_target.starts_with(&canon_scratch) {
        return Err(EdaError::unsafe_path(
            cur.display().to_string(),
            "artifact path escaped scratch_root",
        ));
    }

    let file = File::open(&cur).map_err(|err| EdaError::io(cur.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| EdaError::io(cur.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(EdaError::resource_limit(format!(
            "file `{}` exceeds {max_bytes} bytes",
            cur.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| EdaError::invalid_input(filename, "artifact is not valid UTF-8"))
}

fn ensure_safe_dir_component(dir: &Path, canon_scratch: &Path) -> Result<(), EdaError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            check_no_reparse_point(dir, &meta)?;
            if !meta.is_dir() {
                return Err(EdaError::unsafe_path(
                    dir.display().to_string(),
                    "expected directory component",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(dir).map_err(|err| EdaError::io(dir.display().to_string(), err))?;
            let meta = fs::symlink_metadata(dir)
                .map_err(|err| EdaError::io(dir.display().to_string(), err))?;
            check_no_reparse_point(dir, &meta)?;
        }
        Err(e) => return Err(EdaError::io(dir.display().to_string(), e)),
    }
    let canon =
        fs::canonicalize(dir).map_err(|err| EdaError::io(dir.display().to_string(), err))?;
    if !canon.starts_with(canon_scratch) {
        return Err(EdaError::unsafe_path(
            dir.display().to_string(),
            "directory component escaped scratch_root",
        ));
    }
    Ok(())
}

pub(crate) fn validate_relative_path(rel: &str) -> Result<&Path, EdaError> {
    if rel.is_empty() {
        return Err(EdaError::unsafe_path(rel, "empty relative path"));
    }
    if rel.contains('\0') {
        return Err(EdaError::unsafe_path(rel, "NUL byte in path"));
    }
    if rel.starts_with('/') {
        return Err(EdaError::unsafe_path(rel, "leading `/` forbidden"));
    }
    if rel.contains('\\') {
        return Err(EdaError::unsafe_path(
            rel,
            "backslash `\\` forbidden in relative path",
        ));
    }
    if rel.contains(':') {
        return Err(EdaError::unsafe_path(
            rel,
            "drive letter / colon forbidden in relative path",
        ));
    }
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(EdaError::unsafe_path(
                rel,
                "empty path segment (trailing or doubled `/`)",
            ));
        }
        if segment == "." || segment == ".." {
            return Err(EdaError::unsafe_path(
                rel,
                format!("forbidden `{segment}` path traversal segment"),
            ));
        }
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(EdaError::unsafe_path(rel, "absolute path forbidden"));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(EdaError::unsafe_path(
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

fn check_no_reparse_point(path: &Path, meta: &Metadata) -> Result<(), EdaError> {
    if is_reparse_point(meta) {
        return Err(EdaError::unsafe_path(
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
) -> Result<bool, EdaError> {
    match fs::symlink_metadata(container) {
        Ok(meta) => {
            check_no_reparse_point(container, &meta)?;
            if !meta.is_dir() {
                return Ok(false);
            }
            let canon_container = fs::canonicalize(container)
                .map_err(|err| EdaError::io(container.display().to_string(), err))?;
            if !canon_container.starts_with(canon_root) {
                return Err(CadOrEda::unsafe_path(container, "container escapes root"));
            }
            Ok(canon_crate.starts_with(&canon_container) && canon_crate != canon_container)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(EdaError::io(container.display().to_string(), e)),
    }
}

struct CadOrEda;
impl CadOrEda {
    fn unsafe_path(path: &Path, reason: &str) -> EdaError {
        EdaError::unsafe_path(path.display().to_string(), reason)
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String, EdaError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| EdaError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| EdaError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|err| EdaError::io(path.display().to_string(), err))?;
    if bytes.len() > max_bytes {
        return Err(EdaError::resource_limit(format!(
            "`{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| EdaError::invalid_settings(format!("`{}` is not valid UTF-8", path.display())))
}

fn parse_orchestration_root_toml(
    input: &str,
) -> Result<Option<OrchestrationRootConfig>, EdaError> {
    if input.is_empty() {
        return Err(EdaError::invalid_settings("empty broadsword.toml"));
    }
    if input.len() > INITIAL_MAX_CONFIG_BYTES {
        return Err(EdaError::resource_limit(format!(
            "orchestration broadsword.toml {} bytes exceeds {INITIAL_MAX_CONFIG_BYTES}",
            input.len()
        )));
    }
    for (byte_idx, ch) in input.char_indices() {
        if matches!(ch, '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            return Err(EdaError::invalid_settings(format!(
                "disallowed line separator U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err(EdaError::invalid_settings(format!(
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
            return Err(EdaError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: expected `key = value`"
            )));
        };
        let key = trim_ascii_ws(raw_key);
        validate_toml_key(key, line_num)?;
        if !seen_keys.insert(key.to_string()) {
            return Err(EdaError::invalid_settings(format!(
                "orchestration broadsword.toml line {line_num}: duplicate key `{key}`"
            )));
        }
        let val = trim_ascii_ws(raw_val);
        if val.is_empty() {
            return Err(EdaError::invalid_settings(format!(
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
        _ => Err(EdaError::invalid_settings(
            "incomplete orchestration broadsword.toml: must provide all of root, scratch_dir, projects_dir, worktrees_dir",
        )),
    }
}

fn validate_physical_f64(
    field: &str,
    val: f64,
    min_val: f64,
    max_val: f64,
) -> Result<(), EdaError> {
    if !val.is_finite() {
        return Err(EdaError::non_finite(format!("{field} ({val})")));
    }
    if val != 0.0 && val.abs() < f64::MIN_POSITIVE {
        return Err(EdaError::invalid_settings(format!(
            "subnormal {field} ({val}) rejected"
        )));
    }
    if val < min_val || val > max_val {
        return Err(EdaError::invalid_settings(format!(
            "{field}={val} outside [{min_val}, {max_val}]"
        )));
    }
    Ok(())
}

fn reject_non_lf_line_breaks(input: &str) -> Result<(), EdaError> {
    for (byte_idx, ch) in input.char_indices() {
        if matches!(
            ch,
            '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(EdaError::invalid_settings(format!(
                "disallowed non-LF line break U+{:04X} at byte {byte_idx}",
                ch as u32
            )));
        }
    }
    Ok(())
}

fn split_comment_outside_quotes(line: &str, line_num: usize) -> Result<&str, EdaError> {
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
        return Err(EdaError::invalid_settings(format!(
            "line {line_num}: unterminated string literal"
        )));
    }
    Ok(line)
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn validate_toml_key(key: &str, line_num: usize) -> Result<(), EdaError> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(EdaError::invalid_settings(format!(
            "line {line_num}: invalid TOML key `{key}`"
        )));
    }
    Ok(())
}

fn get_unquoted<'a>(kv: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str, EdaError> {
    let raw = kv
        .get(key)
        .ok_or_else(|| EdaError::invalid_settings(format!("missing `{key}`")))?;
    if raw.starts_with('"') {
        return Err(EdaError::invalid_settings(format!(
            "`{key}` must be an unquoted integer, got `{raw}`"
        )));
    }
    Ok(raw.as_str())
}

fn parse_strict_usize(s: &str, field: &str) -> Result<usize, EdaError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EdaError::invalid_settings(format!(
            "invalid unsigned integer `{s}` for `{field}`"
        )));
    }
    s.parse::<usize>().map_err(|_| {
        EdaError::invalid_settings(format!("integer `{s}` out of range for `{field}`"))
    })
}

fn parse_positive_usize(raw: &str, field: &str) -> Result<usize, EdaError> {
    let v = parse_strict_usize(raw, field)?;
    if v == 0 {
        return Err(EdaError::invalid_settings(format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_strict_u64(s: &str, field: &str) -> Result<u64, EdaError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EdaError::invalid_settings(format!(
            "invalid unsigned u64 `{s}` for `{field}`"
        )));
    }
    s.parse::<u64>().map_err(|_| {
        EdaError::invalid_settings(format!("integer `{s}` out of range for `{field}`"))
    })
}

fn parse_positive_u64(raw: &str, field: &str) -> Result<u64, EdaError> {
    let v = parse_strict_u64(raw, field)?;
    if v == 0 {
        return Err(EdaError::invalid_settings(format!("{field} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_str(raw: &str, field: &str) -> Result<String, EdaError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(EdaError::invalid_settings(format!(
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
                    return Err(EdaError::invalid_settings(format!(
                        "unsupported escape `\\{other}` in `{field}`"
                    )));
                }
                None => {
                    return Err(EdaError::invalid_settings(format!(
                        "trailing backslash in `{field}`"
                    )));
                }
            }
        } else if ch == '"' || ch.is_control() {
            return Err(EdaError::invalid_settings(format!(
                "invalid character in `{field}` string"
            )));
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_strict_f64(s: &str, field: &str) -> Result<f64, EdaError> {
    if s.is_empty() {
        return Err(EdaError::invalid_settings(format!(
            "empty float literal for `{field}`"
        )));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(EdaError::non_finite(format!("{field} literal `{s}`")));
    }
    validate_decimal_grammar(s, field)?;
    let v: f64 = s.parse().map_err(|_| {
        EdaError::invalid_settings(format!("invalid float `{s}` for `{field}`"))
    })?;
    if !v.is_finite() {
        return Err(EdaError::non_finite(format!("{field} overflow `{s}`")));
    }
    if v == 0.0 {
        let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return Err(EdaError::invalid_settings(format!(
                "underflowing non-zero float `{s}` rejected for `{field}`"
            )));
        }
        return Ok(0.0);
    }
    if v.abs() < f64::MIN_POSITIVE {
        return Err(EdaError::invalid_settings(format!(
            "subnormal float `{s}` ({v}) rejected for `{field}`"
        )));
    }
    Ok(v)
}

fn validate_decimal_grammar(s: &str, field: &str) -> Result<(), EdaError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    if i >= bytes.len() {
        return Err(EdaError::invalid_settings(format!(
            "invalid sign-only float `{s}` for `{field}`"
        )));
    }
    if bytes[i] == b'+' || bytes[i] == b'-' {
        return Err(EdaError::invalid_settings(format!(
            "invalid double sign in `{s}` for `{field}`"
        )));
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
        return Err(EdaError::invalid_settings(format!(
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
            return Err(EdaError::invalid_settings(format!(
                "invalid exponent in `{s}` for `{field}`"
            )));
        }
    }
    if i != bytes.len() {
        return Err(EdaError::invalid_settings(format!(
            "unexpected trailing character in `{s}` for `{field}`"
        )));
    }
    Ok(())
}

fn parse_quoted_pos_f64(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, EdaError> {
    let s = parse_quoted_str(kv.get(key).unwrap(), key)?;
    let v = parse_strict_f64(&s, key)?;
    if v <= 0.0 {
        return Err(EdaError::invalid_settings(format!("{key}={v} must be > 0")));
    }
    Ok(v)
}

fn parse_quoted_tol(kv: &BTreeMap<String, String>, key: &str) -> Result<f64, EdaError> {
    let v = parse_quoted_pos_f64(kv, key)?;
    if v > 1.0 {
        return Err(EdaError::invalid_settings(format!(
            "tolerance {key}={v} must be <= 1.0"
        )));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_broadsword_toml_loads_cleanly() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cfg = EdaConfig::load_from_crate_dir(&crate_dir).expect("broadsword.toml should load");
        assert_eq!(cfg.canonical_unit, "mm");
        assert_eq!(cfg.artifact_subdir, "node314-eda");
        assert_eq!(cfg.min_trace_width_mm, 0.25);
        assert_eq!(cfg.min_clearance_mm, 0.20);
        assert_eq!(cfg.min_drill_mm, 0.30);
        assert_eq!(cfg.min_annular_ring_mm, 0.15);
    }

    #[test]
    fn reject_crlf_and_unknown_key() {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
        let crlf = raw.replace('\n', "\r\n");
        assert!(matches!(
            EdaConfig::parse_strict_toml(&crlf),
            Err(EdaError::InvalidSettings { .. })
        ));
        let mut extra = raw.clone();
        extra.push_str("\nunknown_key = 1\n");
        assert!(matches!(
            EdaConfig::parse_strict_toml(&extra),
            Err(EdaError::InvalidSettings { .. })
        ));
    }

    #[test]
    fn validate_relative_path_rejects_traversal_and_windows_paths() {
        assert!(validate_relative_path("node314-eda").is_ok());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("C:foo").is_err());
        assert!(validate_relative_path("a\\b").is_err());
        assert!(validate_relative_path("/abs").is_err());
    }
}
