//! STEP / STL / DXF / PNG / 3MF / OBJ / USDA / USDZ export and the output-root sandbox.
//!
//! Files are written only directly inside a configured export root, named `<stem>.<ext>` where the
//! stem is a validated label (`[A-Za-z0-9_-]{1,64}`), so no separator, `..`, drive prefix or
//! absolute path can reach the filesystem. Writes go to an exclusive temp file that is renamed
//! into place, so a pre-planted symlink at the destination is replaced, never followed.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use brep_kernel::occt_native::StepWriteSchema;

use crate::error::{ErrorCode, ModelError};
use crate::eval::valid_label;
use crate::preview::{self, PreviewOptions, View};
use crate::session::ModelSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Step,
    Stl,
    /// DXF R12 orthographic blueprint (`views`).
    Dxf,
    /// CPU-rendered orthographic preview sheet (`views`).
    Png,
    /// 3MF Core package (`part: "*"` writes every part as one assembly).
    ThreeMf,
    /// Wavefront OBJ with LSCM UVs (`vt`, `f v/vt`); `part: "*"` packs every part in one atlas.
    Obj,
    /// OpenUSD ASCII layer (mm, Z up, preview materials, LSCM `primvars:st`); `part: "*"`
    /// writes every part under one `/Assembly`.
    Usda,
    /// USDZ package (stored, 64-byte aligned) holding the `.usda` layer as `<stem>.usda`.
    Usdz,
}

/// `part` value that selects every part (3MF / OBJ / USD assembly export).
pub const ALL_PARTS: &str = "*";
/// Default file stem of an all-parts export.
pub const ASSEMBLY_STEM: &str = "assembly";

const FORMATS_HINT: &str = "supported formats: step, stl, dxf, png, 3mf, obj, usda, usdz";

impl ExportFormat {
    pub fn parse(s: &str) -> Result<Self, ModelError> {
        match s {
            "step" | "stp" => Ok(Self::Step),
            "stl" => Ok(Self::Stl),
            "dxf" => Ok(Self::Dxf),
            "png" => Ok(Self::Png),
            "3mf" => Ok(Self::ThreeMf),
            "obj" => Ok(Self::Obj),
            "usda" => Ok(Self::Usda),
            "usdz" => Ok(Self::Usdz),
            "gltf" => Err(ModelError::new(
                ErrorCode::Unsupported,
                format!("export format `{s}` is not available in this build"),
            )
            .with_hint(FORMATS_HINT)),
            other => Err(ModelError::new(
                ErrorCode::BadArgument,
                format!("unknown export format `{other}`"),
            )
            .with_hint(FORMATS_HINT)),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Stl => "stl",
            Self::Dxf => "dxf",
            Self::Png => "png",
            Self::ThreeMf => "3mf",
            Self::Obj => "obj",
            Self::Usda => "usda",
            Self::Usdz => "usdz",
        }
    }
}

/// Per-export settings beyond the format.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportOptions {
    pub step_schema: StepWriteSchema,
    /// Views for `dxf` and `png` (all four by default).
    pub views: Vec<View>,
    /// Sheet size for `png`.
    pub size: (u32, u32),
    /// Unwrap settings for `obj`, `usda` and `usdz`.
    pub uv: crate::uv::UvOptions,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            step_schema: StepWriteSchema::Ap214Is,
            views: View::ALL.to_vec(),
            size: (preview::DEFAULT_SIZE, preview::DEFAULT_SIZE),
            uv: crate::uv::UvOptions::default(),
        }
    }
}

/// Parses `ap214` (default), `ap203` or `ap242`.
pub fn parse_step_schema(s: Option<&str>) -> Result<StepWriteSchema, ModelError> {
    match s {
        None | Some("ap214") => Ok(StepWriteSchema::Ap214Is),
        Some("ap203") => Ok(StepWriteSchema::Ap203),
        Some("ap242") => Ok(StepWriteSchema::Ap242Dis),
        Some(other) => Err(ModelError::new(
            ErrorCode::BadArgument,
            format!("unknown step_schema `{other}`"),
        )
        .with_hint("use ap214, ap203 or ap242")),
    }
}

/// Encodes a part without touching the filesystem.
pub fn export_bytes(
    session: &ModelSession,
    part: &str,
    format: ExportFormat,
    schema: StepWriteSchema,
) -> Result<Vec<u8>, ModelError> {
    let opts = ExportOptions {
        step_schema: schema,
        ..ExportOptions::default()
    };
    export_bytes_with(session, part, format, &opts)
}

/// Encodes a part with explicit [`ExportOptions`] (views, PNG size, STEP schema). A `usdz`
/// package names its root layer after [`default_stem`].
pub fn export_bytes_with(
    session: &ModelSession,
    part: &str,
    format: ExportFormat,
    opts: &ExportOptions,
) -> Result<Vec<u8>, ModelError> {
    export_bytes_named(session, part, format, opts, &default_stem(session, part))
}

/// [`export_bytes_with`] for a file named `<stem>.<ext>` (the `usdz` root layer is
/// `<stem>.usda`).
pub fn export_bytes_named(
    session: &ModelSession,
    part: &str,
    format: ExportFormat,
    opts: &ExportOptions,
    stem: &str,
) -> Result<Vec<u8>, ModelError> {
    if format == ExportFormat::Usdz && !valid_label(stem) {
        return Err(rejected(format!(
            "export name `{stem}` is not a plain file stem"
        )));
    }
    if format == ExportFormat::Usda && part == ALL_PARTS {
        return crate::usd::session_usda(session, part, &opts.uv);
    }
    if format == ExportFormat::Usdz && part == ALL_PARTS {
        return crate::usd::session_usdz(session, part, stem, &opts.uv);
    }
    if format == ExportFormat::ThreeMf && part == ALL_PARTS {
        let names = session.part_names();
        if names.is_empty() {
            return Err(
                ModelError::new(ErrorCode::ExportError, "the session has no parts")
                    .with_hint("create one with eval first"),
            );
        }
        let meshes = names
            .iter()
            .filter_map(|n| {
                session
                    .part(n)
                    .map(|p| crate::threemf::body_mesh(n, &p.body))
            })
            .collect::<Result<Vec<_>, _>>()?;
        return crate::threemf::encode(&meshes);
    }
    if format == ExportFormat::Obj && part == ALL_PARTS {
        return crate::uv::unwrap_session(session, None, &opts.uv).map(|a| a.obj_bytes());
    }
    let p = session.part(part).ok_or_else(|| {
        let hint =
            match crate::eval::nearest(part, session.state().parts.keys().map(String::as_str)) {
                Some(n) => format!("did you mean `{n}`?"),
                None => format!("parts: {}", session.part_names().join(", ")),
            };
        ModelError::new(ErrorCode::UnknownName, format!("unknown part `{part}`")).with_hint(hint)
    })?;
    match format {
        ExportFormat::Step => p.body.step_bytes(opts.step_schema),
        ExportFormat::Stl => p.body.stl_bytes(),
        ExportFormat::Dxf => {
            let title = p.label.as_deref().unwrap_or(part);
            crate::drawing::dxf_bytes(&p.body, &opts.views, title)
        }
        ExportFormat::Png => {
            let popts = PreviewOptions {
                width: opts.size.0,
                height: opts.size.1,
                views: opts.views.clone(),
            };
            preview::session_png(session, &[part.to_string()], &popts)
        }
        ExportFormat::ThreeMf => {
            crate::threemf::encode(&[crate::threemf::body_mesh(part, &p.body)?])
        }
        ExportFormat::Obj => {
            let mesh = crate::threemf::body_mesh(part, &p.body)?;
            crate::uv::unwrap_meshes(&[mesh], &opts.uv).map(|a| a.obj_bytes())
        }
        ExportFormat::Usda => crate::usd::session_usda(session, part, &opts.uv),
        ExportFormat::Usdz => crate::usd::session_usdz(session, part, stem, &opts.uv),
    }
}

/// Result of a file export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRecord {
    pub path: PathBuf,
    pub bytes: usize,
    pub format: ExportFormat,
    pub sha256: String,
}

impl ExportRecord {
    pub fn to_json(&self) -> JsonValue {
        json_obj(vec![
            ("path", JsonValue::String(self.path.display().to_string())),
            ("bytes", JsonValue::Int(self.bytes as i64)),
            ("format", JsonValue::String(self.format.extension().into())),
            ("sha256", JsonValue::String(self.sha256.clone())),
        ])
    }
}

fn rejected(msg: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::PathRejected, msg)
        .with_hint("`name` is a bare file stem of 1-64 characters from [A-Za-z0-9_-]; files land directly under --out")
}

/// Resolves `<root>/<stem>.<ext>` after validating the stem and the root.
pub fn sandboxed_path(root: &Path, stem: &str, ext: &str) -> Result<PathBuf, ModelError> {
    if !valid_label(stem) {
        return Err(rejected(format!(
            "export name `{stem}` is not a plain file stem"
        )));
    }
    let root = fs::canonicalize(root)
        .map_err(|e| rejected(format!("export root {} is unusable: {e}", root.display())))?;
    if !root.is_dir() {
        return Err(rejected(format!(
            "export root {} is not a directory",
            root.display()
        )));
    }
    let path = root.join(format!("{stem}.{ext}"));
    if path.parent() != Some(root.as_path()) {
        return Err(rejected("export path escapes the export root"));
    }
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.is_dir()
    {
        return Err(rejected(format!("{} is a directory", path.display())));
    }
    Ok(path)
}

/// Writes `bytes` to `<root>/<stem>.<ext>` atomically.
pub fn write_sandboxed(
    root: &Path,
    stem: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, ModelError> {
    let path = sandboxed_path(root, stem, ext)?;
    let dir = path
        .parent()
        .ok_or_else(|| rejected("export path has no parent"))?;
    let io =
        |e: std::io::Error| ModelError::new(ErrorCode::ExportError, format!("write failed: {e}"));
    let tmp = dir.join(format!(".{stem}.{ext}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(io)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(path)
}

/// File stem used when an export names none: the part's label, then its name
/// ([`ASSEMBLY_STEM`] for [`ALL_PARTS`]).
pub fn default_stem(session: &ModelSession, part: &str) -> String {
    if part == ALL_PARTS {
        return ASSEMBLY_STEM.to_string();
    }
    session
        .part(part)
        .and_then(|p| p.label.clone())
        .unwrap_or_else(|| part.to_string())
}

/// Exports `part` into `root`; the stem defaults to the part's label, then its name.
pub fn export_to(
    session: &ModelSession,
    root: &Path,
    part: &str,
    format: ExportFormat,
    stem: Option<&str>,
    schema: StepWriteSchema,
) -> Result<ExportRecord, ModelError> {
    let opts = ExportOptions {
        step_schema: schema,
        ..ExportOptions::default()
    };
    export_to_with(session, root, part, format, stem, &opts)
}

/// Exports `part`, asking `root` for the destination directory only after the stem is
/// validated and the part encoded, so a refused or failing export touches no directory.
pub fn export_with_root(
    session: &ModelSession,
    part: &str,
    format: ExportFormat,
    stem: Option<&str>,
    opts: &ExportOptions,
    root: impl FnOnce() -> Result<PathBuf, ModelError>,
) -> Result<ExportRecord, ModelError> {
    let default_stem = default_stem(session, part);
    let stem = stem.unwrap_or(&default_stem);
    if !valid_label(stem) {
        return Err(rejected(format!(
            "export name `{stem}` is not a plain file stem"
        )));
    }
    let bytes = export_bytes_named(session, part, format, opts, stem)?;
    write_record(&root()?, stem, format, &bytes)
}

/// [`export_to`] with explicit [`ExportOptions`].
pub fn export_to_with(
    session: &ModelSession,
    root: &Path,
    part: &str,
    format: ExportFormat,
    stem: Option<&str>,
    opts: &ExportOptions,
) -> Result<ExportRecord, ModelError> {
    let default_stem = default_stem(session, part);
    let stem = stem.unwrap_or(&default_stem);
    // Validate the destination before spending time encoding.
    sandboxed_path(root, stem, format.extension())?;
    let bytes = export_bytes_named(session, part, format, opts, stem)?;
    write_record(root, stem, format, &bytes)
}

/// Writes already-encoded bytes under `root` and describes the file.
pub fn write_record(
    root: &Path,
    stem: &str,
    format: ExportFormat,
    bytes: &[u8],
) -> Result<ExportRecord, ModelError> {
    let path = write_sandboxed(root, stem, format.extension(), bytes)?;
    Ok(ExportRecord {
        path,
        bytes: bytes.len(),
        format,
        sha256: foundation::sha256::sha256_hex(bytes),
    })
}

/// Renders the whole session (every part, in name order) as a preview PNG at
/// `<root>/<stem>.png`.
pub fn preview_to(
    session: &ModelSession,
    root: &Path,
    stem: &str,
    opts: &PreviewOptions,
) -> Result<ExportRecord, ModelError> {
    sandboxed_path(root, stem, "png")?;
    let bytes = preview::session_png(session, &[], opts)?;
    write_record(root, stem, ExportFormat::Png, &bytes)
}

/// [`preview_to`] that asks `root` for the destination only once the sheet is rendered.
pub fn preview_with_root(
    session: &ModelSession,
    stem: &str,
    opts: &PreviewOptions,
    root: impl FnOnce() -> Result<PathBuf, ModelError>,
) -> Result<ExportRecord, ModelError> {
    if !valid_label(stem) {
        return Err(rejected(format!(
            "export name `{stem}` is not a plain file stem"
        )));
    }
    let bytes = preview::session_png(session, &[], opts)?;
    write_record(&root()?, stem, ExportFormat::Png, &bytes)
}
