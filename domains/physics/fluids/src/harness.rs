use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::config::{
    FluidsConfig, check_no_reparse_point, validate_physical_f64, validate_relative_path,
};

#[derive(Debug)]
pub enum FluidsError {
    InvalidSettings { detail: String },
    UnsupportedFormat { detail: String },
    OutOfBand { field: String, detail: String },
    ResourceLimit { context: String },
    UnsafePath { path: String, reason: String },
    NonFiniteState { context: String },
    NonConvergence { context: String },
    WorkerFailure { detail: String },
    IncompleteArtifact { detail: String },
    Io { path: String, source: std::io::Error },
}

impl FluidsError {
    pub fn invalid_settings(detail: impl Into<String>) -> Self {
        Self::InvalidSettings {
            detail: detail.into(),
        }
    }

    pub fn unsupported_format(detail: impl Into<String>) -> Self {
        Self::UnsupportedFormat {
            detail: detail.into(),
        }
    }

    pub fn out_of_band(field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::OutOfBand {
            field: field.into(),
            detail: detail.into(),
        }
    }

    pub fn resource_limit(context: impl Into<String>) -> Self {
        Self::ResourceLimit {
            context: context.into(),
        }
    }

    pub fn unsafe_path(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::UnsafePath {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub fn non_finite(context: impl Into<String>) -> Self {
        Self::NonFiniteState {
            context: context.into(),
        }
    }

    pub fn non_convergence(context: impl Into<String>) -> Self {
        Self::NonConvergence {
            context: context.into(),
        }
    }

    pub fn worker_failure(detail: impl Into<String>) -> Self {
        Self::WorkerFailure {
            detail: detail.into(),
        }
    }

    pub fn incomplete_artifact(detail: impl Into<String>) -> Self {
        Self::IncompleteArtifact {
            detail: detail.into(),
        }
    }

    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for FluidsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings { detail } => write!(f, "invalid settings: {detail}"),
            Self::UnsupportedFormat { detail } => write!(f, "unsupported format: {detail}"),
            Self::OutOfBand { field, detail } => write!(f, "out-of-band `{field}`: {detail}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path `{path}`: {reason}"),
            Self::NonFiniteState { context } => write!(f, "non-finite state: {context}"),
            Self::NonConvergence { context } => write!(f, "non-convergence: {context}"),
            Self::WorkerFailure { detail } => write!(f, "worker failure: {detail}"),
            Self::IncompleteArtifact { detail } => write!(f, "incomplete artifact: {detail}"),
            Self::Io { path, source } => write!(f, "I/O error at `{path}`: {source}"),
        }
    }
}

impl std::error::Error for FluidsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub fn canonical_f64_bits(v: f64, context: &str) -> Result<u64, FluidsError> {
    if !v.is_finite() {
        return Err(FluidsError::non_finite(format!(
            "{context}: non-finite f64 ({v})"
        )));
    }
    let normalized = if v == 0.0 { 0.0 } else { v };
    Ok(normalized.to_bits())
}

pub fn decode_finite_f64(bytes: [u8; 8], context: &str) -> Result<f64, FluidsError> {
    let v = f64::from_le_bytes(bytes);
    if !v.is_finite() {
        return Err(FluidsError::non_finite(format!(
            "{context}: decoded non-finite f64"
        )));
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

pub fn validate_finite_slice(name: &str, values: &[f64]) -> Result<(), FluidsError> {
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(FluidsError::non_finite(format!(
                "{name}[{idx}] is non-finite ({v})"
            )));
        }
    }
    Ok(())
}

pub fn validate_non_negative_slice(name: &str, values: &[f64]) -> Result<(), FluidsError> {
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(FluidsError::non_finite(format!(
                "{name}[{idx}] is non-finite ({v})"
            )));
        }
        if v < 0.0 {
            return Err(FluidsError::out_of_band(
                name,
                format!("{name}[{idx}] = {v} must be >= 0"),
            ));
        }
    }
    Ok(())
}

pub fn validate_bounded_slice(
    name: &str,
    values: &[f64],
    min_val: f64,
    max_val: f64,
) -> Result<(), FluidsError> {
    if !min_val.is_finite() || !max_val.is_finite() || min_val > max_val {
        return Err(FluidsError::out_of_band(
            name,
            format!("invalid validation band [{min_val}, {max_val}]"),
        ));
    }
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(FluidsError::non_finite(format!(
                "{name}[{idx}] is non-finite ({v})"
            )));
        }
        if v < min_val || v > max_val {
            return Err(FluidsError::out_of_band(
                name,
                format!("{name}[{idx}] = {v} outside [{min_val}, {max_val}]"),
            ));
        }
    }
    Ok(())
}

pub fn validate_particles_in_bounds(
    positions: &[[f64; 3]],
    min_bound: [f64; 3],
    max_bound: [f64; 3],
) -> Result<(), FluidsError> {
    for axis in 0..3 {
        if !min_bound[axis].is_finite()
            || !max_bound[axis].is_finite()
            || min_bound[axis] > max_bound[axis]
        {
            return Err(FluidsError::out_of_band(
                "particle_bounds",
                format!("invalid domain bounds on axis {axis}"),
            ));
        }
    }
    for (idx, p) in positions.iter().enumerate() {
        for axis in 0..3 {
            let coord = p[axis];
            if !coord.is_finite() {
                return Err(FluidsError::non_finite(format!(
                    "particle[{idx}][{axis}] is non-finite ({coord})"
                )));
            }
            if coord < min_bound[axis] || coord > max_bound[axis] {
                return Err(FluidsError::out_of_band(
                    "particle_position",
                    format!(
                        "particle[{idx}][{axis}] = {coord} outside [{}, {}]",
                        min_bound[axis], max_bound[axis]
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub fn parallel_map_chunks<R, F>(
    total_items: usize,
    workers: usize,
    max_workers: usize,
    chunk_fn: F,
) -> Result<Vec<R>, FluidsError>
where
    R: Send,
    F: Fn(usize, Range<usize>) -> Result<R, FluidsError> + Sync,
{
    if max_workers == 0 {
        return Err(FluidsError::resource_limit("max_workers must be >= 1"));
    }
    if workers == 0 || workers > max_workers {
        return Err(FluidsError::resource_limit(format!(
            "workers={workers} outside 1..={max_workers}"
        )));
    }
    if total_items == 0 {
        return Ok(Vec::new());
    }
    let chunk_count = workers.min(total_items);
    if chunk_count == 1 {
        return Ok(vec![chunk_fn(0, 0..total_items)?]);
    }
    let base = total_items / chunk_count;
    let rem = total_items % chunk_count;
    let mut ranges = Vec::with_capacity(chunk_count);
    let mut start = 0usize;
    for chunk_idx in 0..chunk_count {
        let len = base + usize::from(chunk_idx < rem);
        let end = start + len;
        ranges.push(start..end);
        start = end;
    }

    let mut slots: Vec<Option<Result<R, FluidsError>>> = (0..chunk_count).map(|_| None).collect();
    std::thread::scope(|scope| {
        let chunk_fn_ref = &chunk_fn;
        let mut handles = Vec::with_capacity(chunk_count);
        for (chunk_idx, range) in ranges.into_iter().enumerate() {
            handles.push(scope.spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    chunk_fn_ref(chunk_idx, range)
                }));
                match res {
                    Ok(inner) => (chunk_idx, inner),
                    Err(_) => (
                        chunk_idx,
                        Err(FluidsError::worker_failure(format!(
                            "worker panicked on chunk {chunk_idx}"
                        ))),
                    ),
                }
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok((idx, res)) => {
                    slots[idx] = Some(res);
                }
                Err(_) => {
                    return Err(FluidsError::worker_failure("scoped worker thread panicked"));
                }
            }
        }
        Ok(())
    })?;

    let mut out = Vec::with_capacity(chunk_count);
    for (idx, slot) in slots.into_iter().enumerate() {
        let res = slot.ok_or_else(|| {
            FluidsError::worker_failure(format!("missing worker result for chunk {idx}"))
        })?;
        out.push(res?);
    }
    Ok(out)
}

pub fn parallel_for_chunks<T, F>(
    slice: &mut [T],
    workers: usize,
    max_workers: usize,
    chunk_fn: F,
) -> Result<(), FluidsError>
where
    T: Send,
    F: Fn(usize, usize, &mut [T]) -> Result<(), FluidsError> + Sync,
{
    if max_workers == 0 {
        return Err(FluidsError::resource_limit("max_workers must be >= 1"));
    }
    if workers == 0 || workers > max_workers {
        return Err(FluidsError::resource_limit(format!(
            "workers={workers} outside 1..={max_workers}"
        )));
    }
    if slice.is_empty() {
        return Ok(());
    }
    let total_items = slice.len();
    let chunk_count = workers.min(total_items);
    if chunk_count == 1 {
        return chunk_fn(0, 0, slice);
    }
    let base = total_items / chunk_count;
    let rem = total_items % chunk_count;

    let mut results: Vec<Result<(), FluidsError>> = Vec::with_capacity(chunk_count);
    std::thread::scope(|scope| {
        let chunk_fn_ref = &chunk_fn;
        let mut handles = Vec::with_capacity(chunk_count);
        let mut rest = slice;
        let mut offset = 0usize;
        for chunk_idx in 0..chunk_count {
            let len = base + usize::from(chunk_idx < rem);
            let (head, tail) = rest.split_at_mut(len);
            rest = tail;
            let chunk_start = offset;
            offset += len;
            handles.push(scope.spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    chunk_fn_ref(chunk_idx, chunk_start, head)
                })) {
                    Ok(r) => r,
                    Err(_) => Err(FluidsError::worker_failure(format!(
                        "worker panicked on mutable chunk {chunk_idx}"
                    ))),
                }
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(r) => results.push(r),
                Err(_) => results.push(Err(FluidsError::worker_failure(
                    "scoped worker thread panicked",
                ))),
            }
        }
    });

    for res in results {
        res?;
    }
    Ok(())
}

#[derive(Debug)]
pub struct RunArtifactWriter {
    run_dir: PathBuf,
    canon_run_dir: PathBuf,
    max_output_bytes: u64,
    bytes_written: u64,
    finalized: bool,
}

impl RunArtifactWriter {
    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn is_finalized(&self) -> bool {
        self.finalized
    }

    pub fn write_exclusive_file(&mut self, rel_path: &str, data: &[u8]) -> Result<PathBuf, FluidsError> {
        if rel_path == "manifest.toml" {
            return Err(FluidsError::incomplete_artifact(
                "`manifest.toml` is reserved for publish_manifest_last",
            ));
        }
        self.write_exclusive_file_inner(rel_path, data)
    }

    fn write_exclusive_file_inner(&mut self, rel_path: &str, data: &[u8]) -> Result<PathBuf, FluidsError> {
        if self.finalized {
            return Err(FluidsError::incomplete_artifact(
                "cannot write artifact after manifest publication",
            ));
        }
        let rel = validate_relative_path(rel_path)?;
        let next_bytes = self
            .bytes_written
            .checked_add(data.len() as u64)
            .ok_or_else(|| FluidsError::resource_limit("artifact output byte counter overflow"))?;
        if next_bytes > self.max_output_bytes {
            return Err(FluidsError::resource_limit(format!(
                "artifact output {next_bytes} bytes exceeds max_output_bytes={}",
                self.max_output_bytes
            )));
        }

        let mut cur = self.run_dir.clone();
        let components: Vec<_> = rel.components().collect();
        if components.is_empty() {
            return Err(FluidsError::unsafe_path(rel_path, "empty relative path"));
        }
        for comp in &components[..components.len() - 1] {
            cur.push(comp.as_os_str());
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    check_no_reparse_point(&cur, &meta)?;
                    if !meta.is_dir() {
                        return Err(FluidsError::unsafe_path(
                            cur.display().to_string(),
                            "expected directory component",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cur)
                        .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
                    let meta = fs::symlink_metadata(&cur)
                        .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
                    check_no_reparse_point(&cur, &meta)?;
                }
                Err(e) => return Err(FluidsError::io(cur.display().to_string(), e)),
            }
            let canon_cur = fs::canonicalize(&cur)
                .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
            if !canon_cur.starts_with(&self.canon_run_dir) {
                return Err(FluidsError::unsafe_path(
                    cur.display().to_string(),
                    "escaped run directory during creation",
                ));
            }
        }

        let target = self.run_dir.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            check_no_reparse_point(&target, &meta)?;
        }

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|err| FluidsError::io(target.display().to_string(), err))?;
        // Preserve the first I/O error directly if writing or flushing fails.
        if let Err(write_err) = file.write_all(data) {
            return Err(FluidsError::io(target.display().to_string(), write_err));
        }
        if let Err(flush_err) = file.flush() {
            return Err(FluidsError::io(target.display().to_string(), flush_err));
        }

        let canon_parent = target
            .parent()
            .ok_or_else(|| FluidsError::unsafe_path(rel_path, "missing parent"))
            .and_then(|p| {
                fs::canonicalize(p).map_err(|err| FluidsError::io(p.display().to_string(), err))
            })?;
        if !canon_parent.starts_with(&self.canon_run_dir) {
            return Err(FluidsError::unsafe_path(
                target.display().to_string(),
                "parent escaped run directory",
            ));
        }

        self.bytes_written = next_bytes;
        Ok(target)
    }

    pub fn publish_manifest_last(&mut self, manifest_toml: &str) -> Result<PathBuf, FluidsError> {
        if self.finalized {
            return Err(FluidsError::incomplete_artifact(
                "manifest already published",
            ));
        }
        let path = self.write_exclusive_file_inner("manifest.toml", manifest_toml.as_bytes())?;
        self.finalized = true;
        Ok(path)
    }
}

pub fn create_exclusive_run_dir(
    scratch_root: &Path,
    artifact_subdir: &str,
    run_id: &str,
    max_output_bytes: u64,
) -> Result<RunArtifactWriter, FluidsError> {
    if max_output_bytes == 0 {
        return Err(FluidsError::resource_limit("max_output_bytes must be > 0"));
    }
    let subdir_rel = validate_relative_path(artifact_subdir)?;
    let run_rel = validate_relative_path(run_id)?;
    if run_rel.components().count() != 1 {
        return Err(FluidsError::unsafe_path(
            run_id,
            "run_id must be a single path segment",
        ));
    }

    let scratch_meta = fs::symlink_metadata(scratch_root)
        .map_err(|err| FluidsError::io(scratch_root.display().to_string(), err))?;
    check_no_reparse_point(scratch_root, &scratch_meta)?;
    if !scratch_meta.is_dir() {
        return Err(FluidsError::unsafe_path(
            scratch_root.display().to_string(),
            "scratch_root is not a directory",
        ));
    }
    let canon_scratch = fs::canonicalize(scratch_root)
        .map_err(|err| FluidsError::io(scratch_root.display().to_string(), err))?;

    let mut cur = scratch_root.to_path_buf();
    for comp in subdir_rel.components() {
        cur.push(comp.as_os_str());
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                check_no_reparse_point(&cur, &meta)?;
                if !meta.is_dir() {
                    return Err(FluidsError::unsafe_path(
                        cur.display().to_string(),
                        "artifact_subdir component is not a directory",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur)
                    .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
                check_no_reparse_point(&cur, &meta)?;
            }
            Err(e) => return Err(FluidsError::io(cur.display().to_string(), e)),
        }
        let canon_cur = fs::canonicalize(&cur)
            .map_err(|err| FluidsError::io(cur.display().to_string(), err))?;
        if !canon_cur.starts_with(&canon_scratch) {
            return Err(FluidsError::unsafe_path(
                cur.display().to_string(),
                "artifact_subdir escaped scratch_root",
            ));
        }
    }

    let run_dir = cur.join(run_rel);
    fs::create_dir(&run_dir)
        .map_err(|err| FluidsError::io(run_dir.display().to_string(), err))?;
    let run_meta = fs::symlink_metadata(&run_dir)
        .map_err(|err| FluidsError::io(run_dir.display().to_string(), err))?;
    check_no_reparse_point(&run_dir, &run_meta)?;
    let canon_run_dir = fs::canonicalize(&run_dir)
        .map_err(|err| FluidsError::io(run_dir.display().to_string(), err))?;
    if !canon_run_dir.starts_with(&canon_scratch) {
        return Err(FluidsError::unsafe_path(
            run_dir.display().to_string(),
            "run_dir escaped scratch_root",
        ));
    }

    Ok(RunArtifactWriter {
        run_dir,
        canon_run_dir,
        max_output_bytes,
        bytes_written: 0,
        finalized: false,
    })
}

pub fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, FluidsError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    check_no_reparse_point(path, &meta)?;
    let file = File::open(path).map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| FluidsError::io(path.display().to_string(), err))?;
    if buf.len() > max_bytes {
        return Err(FluidsError::resource_limit(format!(
            "file `{}` exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(buf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum GridChannel {
    Density = 0,
    Temperature = 1,
    Fuel = 2,
    Pressure = 3,
    Divergence = 4,
}

impl GridChannel {
    pub fn from_u32(v: u32) -> Result<Self, FluidsError> {
        match v {
            0 => Ok(Self::Density),
            1 => Ok(Self::Temperature),
            2 => Ok(Self::Fuel),
            3 => Ok(Self::Pressure),
            4 => Ok(Self::Divergence),
            _ => Err(FluidsError::unsupported_format(format!(
                "unknown F33G channel {v}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridFrame {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub spacing: f64,
    pub time: f64,
    pub channel: GridChannel,
    pub values: Vec<f64>,
}

impl GridFrame {
    pub const MAGIC: &'static [u8; 4] = b"F33G";
    pub const VERSION: u32 = 1;
    pub const HEADER_BYTES: usize = 40;

    pub fn new(
        dims: [usize; 3],
        spacing: f64,
        time: f64,
        channel: GridChannel,
        values: Vec<f64>,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        let [nx, ny, nz] = dims;
        let expected_cells = config.validate_grid_dims(nx, ny, nz)?;
        let expected_bytes = Self::checked_byte_len(expected_cells, config.max_frame_bytes)?;
        let _ = expected_bytes;
        validate_physical_f64("spacing", spacing, config.spacing_min, config.spacing_max)?;
        validate_time_value(time)?;
        if values.len() != expected_cells {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33G value count {} != expected {expected_cells}",
                values.len()
            )));
        }
        validate_finite_slice("grid_frame_values", &values)?;
        Ok(Self {
            nx,
            ny,
            nz,
            spacing,
            time: if time == 0.0 { 0.0 } else { time },
            channel,
            values,
        })
    }

    pub fn checked_byte_len(cell_count: usize, max_frame_bytes: usize) -> Result<usize, FluidsError> {
        let payload = cell_count
            .checked_mul(8)
            .ok_or_else(|| FluidsError::resource_limit("F33G payload size overflow"))?;
        let total = Self::HEADER_BYTES
            .checked_add(payload)
            .ok_or_else(|| FluidsError::resource_limit("F33G frame size overflow"))?;
        if total > max_frame_bytes {
            return Err(FluidsError::resource_limit(format!(
                "F33G frame size {total} exceeds max_frame_bytes={max_frame_bytes}"
            )));
        }
        Ok(total)
    }

    pub fn encode(&self, config: &FluidsConfig) -> Result<Vec<u8>, FluidsError> {
        let cells = config.validate_grid_dims(self.nx, self.ny, self.nz)?;
        if self.values.len() != cells {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33G values len {} != expected {cells}",
                self.values.len()
            )));
        }
        let total = Self::checked_byte_len(cells, config.max_frame_bytes)?;
        validate_physical_f64("spacing", self.spacing, config.spacing_min, config.spacing_max)?;
        validate_time_value(self.time)?;
        validate_finite_slice("grid_frame_values", &self.values)?;

        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(Self::MAGIC);
        out.extend_from_slice(&Self::VERSION.to_le_bytes());
        out.extend_from_slice(&(self.nx as u32).to_le_bytes());
        out.extend_from_slice(&(self.ny as u32).to_le_bytes());
        out.extend_from_slice(&(self.nz as u32).to_le_bytes());
        out.extend_from_slice(&canonical_f64_bits(self.spacing, "F33G spacing")?.to_le_bytes());
        out.extend_from_slice(&canonical_f64_bits(self.time, "F33G time")?.to_le_bytes());
        out.extend_from_slice(&(self.channel as u32).to_le_bytes());
        for &v in &self.values {
            out.extend_from_slice(&canonical_f64_bits(v, "F33G value")?.to_le_bytes());
        }
        Ok(out)
    }

    pub fn decode_exact(bytes: &[u8], config: &FluidsConfig) -> Result<Self, FluidsError> {
        if bytes.len() < Self::HEADER_BYTES {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33G header truncated: {} < {}",
                bytes.len(),
                Self::HEADER_BYTES
            )));
        }
        if &bytes[0..4] != Self::MAGIC {
            return Err(FluidsError::unsupported_format("invalid F33G magic"));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != Self::VERSION {
            return Err(FluidsError::unsupported_format(format!(
                "unsupported F33G version {version}"
            )));
        }
        let nx = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let ny = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let nz = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
        let cells = config.validate_grid_dims(nx, ny, nz)?;
        let expected_len = Self::checked_byte_len(cells, config.max_frame_bytes)?;

        let spacing = decode_finite_f64(bytes[20..28].try_into().unwrap(), "F33G spacing")?;
        validate_physical_f64("spacing", spacing, config.spacing_min, config.spacing_max)?;
        let time = decode_finite_f64(bytes[28..36].try_into().unwrap(), "F33G time")?;
        validate_time_value(time)?;
        let channel = GridChannel::from_u32(u32::from_le_bytes(bytes[36..40].try_into().unwrap()))?;

        if bytes.len() < expected_len {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33G truncated payload: {} < {expected_len}",
                bytes.len()
            )));
        }
        if bytes.len() > expected_len {
            return Err(FluidsError::unsupported_format(format!(
                "F33G trailing unread bytes: {} > {expected_len}",
                bytes.len()
            )));
        }

        let mut values = Vec::with_capacity(cells);
        let (chunks, rem) = bytes[Self::HEADER_BYTES..].as_chunks::<8>();
        debug_assert!(rem.is_empty());
        for &chunk in chunks {
            let v = decode_finite_f64(chunk, "F33G value")?;
            values.push(v);
        }
        Ok(Self {
            nx,
            ny,
            nz,
            spacing,
            time,
            channel,
            values,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleRecord {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub density: f64,
    pub mass: f64,
}

impl ParticleRecord {
    pub const BYTE_LEN: usize = 64;

    pub fn validate(&self) -> Result<(), FluidsError> {
        let fields = [
            ("x", self.x),
            ("y", self.y),
            ("z", self.z),
            ("vx", self.vx),
            ("vy", self.vy),
            ("vz", self.vz),
            ("density", self.density),
            ("mass", self.mass),
        ];
        for (name, v) in fields {
            if !v.is_finite() {
                return Err(FluidsError::non_finite(format!(
                    "particle.{name} is non-finite ({v})"
                )));
            }
        }
        if self.density <= 0.0 {
            return Err(FluidsError::out_of_band(
                "particle.density",
                format!("density {} must be > 0", self.density),
            ));
        }
        if self.mass <= 0.0 {
            return Err(FluidsError::out_of_band(
                "particle.mass",
                format!("mass {} must be > 0", self.mass),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParticleFrame {
    pub time: f64,
    pub particles: Vec<ParticleRecord>,
}

impl ParticleFrame {
    pub const MAGIC: &'static [u8; 4] = b"F33P";
    pub const VERSION: u32 = 1;
    pub const HEADER_BYTES: usize = 24;

    pub fn new(
        time: f64,
        particles: Vec<ParticleRecord>,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        config.validate_particle_count(particles.len())?;
        Self::checked_byte_len(particles.len(), config.max_frame_bytes)?;
        validate_time_value(time)?;
        for p in &particles {
            p.validate()?;
        }
        Ok(Self {
            time: if time == 0.0 { 0.0 } else { time },
            particles,
        })
    }

    pub fn checked_byte_len(count: usize, max_frame_bytes: usize) -> Result<usize, FluidsError> {
        let payload = count
            .checked_mul(ParticleRecord::BYTE_LEN)
            .ok_or_else(|| FluidsError::resource_limit("F33P payload size overflow"))?;
        let total = Self::HEADER_BYTES
            .checked_add(payload)
            .ok_or_else(|| FluidsError::resource_limit("F33P frame size overflow"))?;
        if total > max_frame_bytes {
            return Err(FluidsError::resource_limit(format!(
                "F33P frame size {total} exceeds max_frame_bytes={max_frame_bytes}"
            )));
        }
        Ok(total)
    }

    pub fn encode(&self, config: &FluidsConfig) -> Result<Vec<u8>, FluidsError> {
        config.validate_particle_count(self.particles.len())?;
        let total = Self::checked_byte_len(self.particles.len(), config.max_frame_bytes)?;
        validate_time_value(self.time)?;
        for p in &self.particles {
            p.validate()?;
        }

        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(Self::MAGIC);
        out.extend_from_slice(&Self::VERSION.to_le_bytes());
        out.extend_from_slice(&(self.particles.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&canonical_f64_bits(self.time, "F33P time")?.to_le_bytes());
        for p in &self.particles {
            for (name, val) in [
                ("x", p.x),
                ("y", p.y),
                ("z", p.z),
                ("vx", p.vx),
                ("vy", p.vy),
                ("vz", p.vz),
                ("density", p.density),
                ("mass", p.mass),
            ] {
                out.extend_from_slice(&canonical_f64_bits(val, name)?.to_le_bytes());
            }
        }
        Ok(out)
    }

    pub fn decode_exact(bytes: &[u8], config: &FluidsConfig) -> Result<Self, FluidsError> {
        if bytes.len() < Self::HEADER_BYTES {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33P header truncated: {} < {}",
                bytes.len(),
                Self::HEADER_BYTES
            )));
        }
        if &bytes[0..4] != Self::MAGIC {
            return Err(FluidsError::unsupported_format("invalid F33P magic"));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != Self::VERSION {
            return Err(FluidsError::unsupported_format(format!(
                "unsupported F33P version {version}"
            )));
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        config.validate_particle_count(count)?;
        let expected_len = Self::checked_byte_len(count, config.max_frame_bytes)?;

        let flags = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if flags != 0 {
            return Err(FluidsError::unsupported_format(format!(
                "unsupported F33P flags {flags}"
            )));
        }
        let time = decode_finite_f64(bytes[16..24].try_into().unwrap(), "F33P time")?;
        validate_time_value(time)?;

        if bytes.len() < expected_len {
            return Err(FluidsError::incomplete_artifact(format!(
                "F33P truncated payload: {} < {expected_len}",
                bytes.len()
            )));
        }
        if bytes.len() > expected_len {
            return Err(FluidsError::unsupported_format(format!(
                "F33P trailing unread bytes: {} > {expected_len}",
                bytes.len()
            )));
        }

        let mut particles = Vec::with_capacity(count);
        let (chunks, rem) = bytes[Self::HEADER_BYTES..].as_chunks::<{ ParticleRecord::BYTE_LEN }>();
        debug_assert!(rem.is_empty());
        for chunk in chunks {
            let p = ParticleRecord {
                x: decode_finite_f64(chunk[0..8].try_into().unwrap(), "particle.x")?,
                y: decode_finite_f64(chunk[8..16].try_into().unwrap(), "particle.y")?,
                z: decode_finite_f64(chunk[16..24].try_into().unwrap(), "particle.z")?,
                vx: decode_finite_f64(chunk[24..32].try_into().unwrap(), "particle.vx")?,
                vy: decode_finite_f64(chunk[32..40].try_into().unwrap(), "particle.vy")?,
                vz: decode_finite_f64(chunk[40..48].try_into().unwrap(), "particle.vz")?,
                density: decode_finite_f64(chunk[48..56].try_into().unwrap(), "particle.density")?,
                mass: decode_finite_f64(chunk[56..64].try_into().unwrap(), "particle.mass")?,
            };
            p.validate()?;
            particles.push(p);
        }
        Ok(Self { time, particles })
    }
}

fn validate_time_value(time: f64) -> Result<(), FluidsError> {
    if !time.is_finite() {
        return Err(FluidsError::non_finite(format!(
            "time must be finite ({time})"
        )));
    }
    if time < 0.0 {
        return Err(FluidsError::out_of_band(
            "time",
            format!("time {time} must be >= 0"),
        ));
    }
    if time > 0.0 && time < f64::MIN_POSITIVE {
        return Err(FluidsError::out_of_band(
            "time",
            format!("subnormal positive time {time} rejected"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct MetricReport {
    pub case_name: String,
    pub resolution: String,
    pub norm: String,
    pub measured: f64,
    pub bound: f64,
    pub samples: usize,
}

impl MetricReport {
    pub fn check_budget(&self) -> Result<(), FluidsError> {
        if self.samples == 0 {
            return Err(FluidsError::out_of_band(
                &self.case_name,
                format!("empty sample set for `{}`", self.norm),
            ));
        }
        if !self.measured.is_finite() || !self.bound.is_finite() {
            return Err(FluidsError::non_finite(format!(
                "metric `{}` for `{}` is non-finite",
                self.norm, self.case_name
            )));
        }
        println!(
            "[metric] case={} resolution={} norm={} measured={:.6e} bound={:.6e} samples={}",
            self.case_name, self.resolution, self.norm, self.measured, self.bound, self.samples
        );
        if self.measured > self.bound {
            return Err(FluidsError::out_of_band(
                &self.case_name,
                format!(
                    "{} ({}) measured={:.6e} exceeds bound={:.6e} (samples={})",
                    self.norm, self.resolution, self.measured, self.bound, self.samples
                ),
            ));
        }
        Ok(())
    }
}
