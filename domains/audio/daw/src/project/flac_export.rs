//! Opt-in, file-backed lossless export of a [`StemRender`] (master plus every
//! track and aux bus stem) to stereo 48 kHz PCM16 FLAC in Matroska, streamed
//! in chunks through `mediaio`'s isolated royalty-free software registry.
//!
//! [`Project::bounce`] and [`Project::bounce_chain`] are unchanged: this is a
//! separate path that writes files instead of returning WAV byte vectors. It
//! uses the same PCM16 quantisation and the same fail-closed overload rule as
//! the bounce, so a decoded export matches the bounce sample for sample.
//!
//! Every sample, path, name and destination is validated before any file is
//! created. Each output streams into a fresh sibling temporary file
//! (`create_new`) that is published under its final name only after the
//! muxer finishes; temporary files are removed on error or drop.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::sha256::sha256_reader;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, CodecBackendId, CodecDirection, CodecError, CodecId,
    CodecRegistry,
};
use mediaio::pipeline::MediaStreamWriter;

use super::{Project, RATE, StemRender};

const CHANNELS: u16 = 2;
/// Bytes of one stereo PCM16 frame.
const FRAME_BYTES: usize = CHANNELS as usize * 2;
/// Same tolerance as the bounce's PCM16 encoder.
const OVERLOAD: f64 = 1.0 + 1e-12;
/// Stem file names are cut to this many bytes before the extension.
const MAX_STEM_NAME: usize = 96;

/// Default number of stereo frames per encoder push (0.1 s at 48 kHz).
pub const DEFAULT_FLAC_CHUNK_FRAMES: usize = 4_800;
/// Largest accepted [`FlacExportOptions::chunk_frames`] (10 s at 48 kHz).
pub const MAX_FLAC_CHUNK_FRAMES: usize = 480_000;

/// Where and how [`export_stem_render_to_flac_matroska`] writes its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlacExportOptions {
    /// Destination of the master; must end in `.mka` or `.mkv` and sit in an
    /// existing directory.
    pub master_path: PathBuf,
    /// Existing directory for one `<sanitized stem name>.mka` per track and
    /// aux bus stem. `None` writes only the master.
    pub stems_dir: Option<PathBuf>,
    /// Stereo frames per encoder push, `1..=MAX_FLAC_CHUNK_FRAMES`.
    pub chunk_frames: usize,
    /// Replace existing regular files. When `false` (the default) any
    /// existing destination rejects the whole export before writing.
    pub overwrite: bool,
}

impl FlacExportOptions {
    /// Master only, default chunk size, never overwriting.
    #[must_use]
    pub fn new(master_path: impl Into<PathBuf>) -> Self {
        Self {
            master_path: master_path.into(),
            stems_dir: None,
            chunk_frames: DEFAULT_FLAC_CHUNK_FRAMES,
            overwrite: false,
        }
    }

    /// Also writes every stem into `stems_dir`.
    #[must_use]
    pub fn with_stems_dir(mut self, stems_dir: impl Into<PathBuf>) -> Self {
        self.stems_dir = Some(stems_dir.into());
        self
    }
}

/// What a successful export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlacExportReport {
    /// Encoder backend of every written file
    /// ([`CodecBackendId::FfmpegRoyaltyFree`]).
    pub backend: CodecBackendId,
    /// Version string the isolated registry reports for the FLAC encoder.
    pub backend_version: Option<String>,
    /// `48_000`.
    pub sample_rate: u32,
    /// `2`.
    pub channels: u16,
    /// Stereo frames in the master and in every stem.
    pub total_frames: u64,
    /// Final master path as given in the options.
    pub master_path: PathBuf,
    /// Lowercase hex SHA-256 of the master file on disk.
    pub master_sha256: String,
    /// `(stem name, final path, lowercase hex SHA-256)` in stem order (track
    /// stems, then aux bus returns). Empty without a stems directory.
    pub stem_files: Vec<(String, PathBuf, String)>,
}

/// Why an export wrote nothing (or, for [`FlacExportError::Commit`], not
/// everything).
#[derive(Debug, Clone, PartialEq)]
pub enum FlacExportError {
    /// The project could not render (no takes, a CLAP insert, invalid data).
    Project(String),
    /// The render has no frames or no stems.
    Empty,
    /// Invalid options (chunk size, extension, missing directory).
    InvalidOptions(String),
    /// A stem's length differs from the master's.
    LengthMismatch {
        stem: String,
        expected: usize,
        actual: usize,
    },
    /// A NaN or infinite sample.
    NonFinite {
        stem: String,
        frame: usize,
        channel: usize,
    },
    /// A sample outside `[-1, 1]` (beyond the bounce's `1e-12` tolerance).
    Overload {
        stem: String,
        frame: usize,
        channel: usize,
        value: f64,
    },
    /// Two stems (or a stem and the master) map to the same file name.
    NameCollision {
        first: String,
        second: String,
        file: String,
    },
    /// A `..` component, symbolic link or reparse point, or a non-file destination.
    UntrustedPath(String),
    /// A destination exists and `overwrite` is `false`.
    DestinationExists(PathBuf),
    /// The encoder resolved to an unexpected backend.
    UnexpectedBackend(Option<CodecBackendId>),
    /// Encoding or muxing failed.
    Media(CodecError),
    /// A filesystem operation failed.
    Io(String),
    /// Publishing failed after `published` files were already in place.
    Commit { published: usize, detail: String },
}

impl fmt::Display for FlacExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project(msg) => write!(f, "project render failed: {msg}"),
            Self::Empty => write!(f, "nothing to export: the render has no frames or stems"),
            Self::InvalidOptions(msg) => write!(f, "invalid export options: {msg}"),
            Self::LengthMismatch {
                stem,
                expected,
                actual,
            } => write!(f, "stem {stem:?} has {actual} frames, expected {expected}"),
            Self::NonFinite {
                stem,
                frame,
                channel,
            } => write!(
                f,
                "stem {stem:?} frame {frame} channel {channel} is not finite"
            ),
            Self::Overload {
                stem,
                frame,
                channel,
                value,
            } => write!(
                f,
                "stem overload, lower the strip level: {stem:?} frame {frame} channel {channel} is {value}"
            ),
            Self::NameCollision {
                first,
                second,
                file,
            } => write!(f, "{first:?} and {second:?} both export to {file:?}"),
            Self::UntrustedPath(msg) => write!(f, "untrusted path: {msg}"),
            Self::DestinationExists(path) => {
                write!(f, "{} exists and overwrite is off", path.display())
            }
            Self::UnexpectedBackend(backend) => {
                write!(
                    f,
                    "FLAC encoder resolved to {backend:?}, expected FfmpegRoyaltyFree"
                )
            }
            Self::Media(err) => write!(f, "FLAC/Matroska write failed: {err}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
            Self::Commit { published, detail } => write!(
                f,
                "publishing failed after {published} file(s) were in place: {detail}"
            ),
        }
    }
}

impl std::error::Error for FlacExportError {}

type ExportResult<T> = std::result::Result<T, FlacExportError>;

impl Project {
    /// Renders one fresh offline pass with [`Project::render_bus_stems`] and
    /// writes it with [`export_stem_render_to_flac_matroska`]. Projects with a
    /// CLAP insert are rejected (no instances are supplied), as are projects
    /// without takes. Nothing is written when rendering fails.
    pub fn export_flac_matroska(
        &self,
        options: &FlacExportOptions,
    ) -> ExportResult<FlacExportReport> {
        let render = self
            .render_bus_stems(Vec::new())
            .map_err(FlacExportError::Project)?;
        export_stem_render_to_flac_matroska(&render, options)
    }
}

/// Streams the master and (with [`FlacExportOptions::stems_dir`]) every track
/// and aux bus stem of `render` to stereo 48 kHz PCM16 FLAC in Matroska.
///
/// Samples, lengths, paths, stem file names and destinations are all checked
/// before the first file is created. Each output is encoded through
/// [`CodecRegistry::royalty_free_only`] into a sibling temporary file and
/// published only after every output finished encoding.
pub fn export_stem_render_to_flac_matroska(
    render: &StemRender,
    options: &FlacExportOptions,
) -> ExportResult<FlacExportReport> {
    if options.chunk_frames == 0 || options.chunk_frames > MAX_FLAC_CHUNK_FRAMES {
        return Err(FlacExportError::InvalidOptions(format!(
            "chunk_frames {} is outside 1..={MAX_FLAC_CHUNK_FRAMES}",
            options.chunk_frames
        )));
    }
    let frames = render.master.len();
    if frames == 0 || render.tracks.len() + render.buses.len() == 0 {
        return Err(FlacExportError::Empty);
    }
    check_samples("master", &render.master, frames)?;
    for (name, samples) in render.tracks.iter().chain(&render.buses) {
        check_samples(name, samples, frames)?;
    }

    let master = Destination::new(&options.master_path, options.overwrite)?;
    let mut outputs = vec![("master", &render.master, master)];
    if let Some(dir) = &options.stems_dir {
        let dir = trusted_dir(dir)?;
        let mut taken: BTreeMap<String, String> = BTreeMap::new();
        if outputs[0].2.parent == dir {
            taken.insert(fold(&outputs[0].2.file_name), "master".into());
        }
        for (name, samples) in render.tracks.iter().chain(&render.buses) {
            let file = stem_file_name(name);
            if let Some(first) = taken.insert(fold(&file), name.clone()) {
                return Err(FlacExportError::NameCollision {
                    first,
                    second: name.clone(),
                    file,
                });
            }
            let dest = Destination::new(&dir.join(&file), options.overwrite)?;
            outputs.push((name.as_str(), samples, dest));
        }
    }

    let registry = CodecRegistry::royalty_free_only();
    let config =
        AudioStreamConfig::encode(AudioCodec::Flac, RATE, CHANNELS, AudioSampleFormat::I16);
    let mut staged = Vec::with_capacity(outputs.len());
    for (_, samples, dest) in &outputs {
        let temp = TempFile::create(dest)?;
        encode(
            &registry,
            &config,
            &temp.path,
            samples,
            options.chunk_frames,
        )?;
        let sha = temp.sha256()?;
        staged.push((temp, sha));
    }

    let mut published: Vec<&Destination> = Vec::with_capacity(outputs.len());
    let mut hashes = Vec::with_capacity(outputs.len());
    for ((_, _, dest), (temp, sha)) in outputs.iter().zip(staged) {
        if let Err(detail) = temp.publish(dest) {
            // Newly created files are ours to withdraw; replaced files cannot be restored.
            let mut kept = 0;
            for done in &published {
                if done.overwrite || std::fs::remove_file(&done.path).is_err() {
                    kept += 1;
                }
            }
            return Err(FlacExportError::Commit {
                published: kept,
                detail,
            });
        }
        published.push(dest);
        hashes.push(sha);
    }

    let backend_version = registry
        .backend_version(CodecId::Audio(AudioCodec::Flac), CodecDirection::Encode)
        .filter(|(id, _)| *id == CodecBackendId::FfmpegRoyaltyFree)
        .map(|(_, version)| version);
    let mut hashes = hashes.into_iter();
    let master_sha256 = hashes.next().unwrap_or_default();
    let stem_files = outputs[1..]
        .iter()
        .zip(hashes)
        .map(|((name, _, dest), sha)| ((*name).to_owned(), dest.path.clone(), sha))
        .collect();
    Ok(FlacExportReport {
        backend: CodecBackendId::FfmpegRoyaltyFree,
        backend_version,
        sample_rate: RATE,
        channels: CHANNELS,
        total_frames: frames as u64,
        master_path: options.master_path.clone(),
        master_sha256,
        stem_files,
    })
}

fn check_samples(stem: &str, samples: &[[f64; 2]], frames: usize) -> ExportResult<()> {
    if samples.len() != frames {
        return Err(FlacExportError::LengthMismatch {
            stem: stem.into(),
            expected: frames,
            actual: samples.len(),
        });
    }
    for (frame, pair) in samples.iter().enumerate() {
        for (channel, &value) in pair.iter().enumerate() {
            if !value.is_finite() {
                return Err(FlacExportError::NonFinite {
                    stem: stem.into(),
                    frame,
                    channel,
                });
            }
            if value.abs() > OVERLOAD {
                return Err(FlacExportError::Overload {
                    stem: stem.into(),
                    frame,
                    channel,
                    value,
                });
            }
        }
    }
    Ok(())
}

/// The bounce's PCM16 quantisation (`render.rs`), so exports match it exactly.
fn pcm16(value: f64) -> i16 {
    (value * 32768.).round() as i16
}

fn encode(
    registry: &CodecRegistry,
    config: &AudioStreamConfig,
    path: &Path,
    samples: &[[f64; 2]],
    chunk_frames: usize,
) -> ExportResult<()> {
    let mut writer = MediaStreamWriter::create_with_registry(
        registry,
        path,
        Some("matroska"),
        None,
        Some(config),
    )
    .map_err(FlacExportError::Media)?;
    let backend = writer.audio_backend();
    if backend != Some(CodecBackendId::FfmpegRoyaltyFree) {
        return Err(FlacExportError::UnexpectedBackend(backend));
    }
    let mut buffer = AudioBuffer {
        sample_rate: RATE,
        channels: CHANNELS,
        format: AudioSampleFormat::I16,
        data: Vec::with_capacity(chunk_frames * FRAME_BYTES),
    };
    for chunk in samples.chunks(chunk_frames) {
        buffer.data.clear();
        for &value in chunk.iter().flatten() {
            buffer.data.extend_from_slice(&pcm16(value).to_le_bytes());
        }
        writer
            .write_audio(&buffer)
            .map_err(FlacExportError::Media)?;
    }
    writer.finish().map_err(FlacExportError::Media)
}

/// Case-folded key, so names that differ only in case collide on every platform.
fn fold(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// `<name>.mka` keeping ASCII letters, digits, `-` and `_` and mapping every
/// other character to `_`. Windows device names get a trailing `_`.
fn stem_file_name(name: &str) -> String {
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_STEM_NAME)
        .collect();
    if base.is_empty() {
        base.push('_');
    }
    let upper = base.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        base.push('_');
    }
    format!("{base}.mka")
}

fn untrusted(path: &Path, why: impl fmt::Display) -> FlacExportError {
    FlacExportError::UntrustedPath(format!("{}: {why}", path.display()))
}

fn io_err(path: &Path, err: impl fmt::Display) -> FlacExportError {
    FlacExportError::Io(format!("{}: {err}", path.display()))
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Absolute form of `path`, rejecting empty paths and `..` components (checked
/// on the caller's path: on Windows `std::path::absolute` drops `..`).
fn absolute(path: &Path) -> ExportResult<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(untrusted(path, "empty path"));
    }
    if path
        .components()
        .any(|c| c == Component::ParentDir || matches!(c, Component::Normal(s) if s == ".."))
    {
        return Err(untrusted(path, "contains a `..` component"));
    }
    std::path::absolute(path).map_err(|e| io_err(path, e))
}

/// An existing directory with no symbolic link or reparse point at any level.
fn trusted_dir(path: &Path) -> ExportResult<PathBuf> {
    let abs = absolute(path)?;
    let chain: Vec<&Path> = abs
        .ancestors()
        .take_while(|dir| dir.parent().is_some())
        .collect();
    for &dir in chain.iter().rev() {
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| FlacExportError::InvalidOptions(format!("{}: {e}", dir.display())))?;
        if is_link(&meta) {
            return Err(untrusted(
                path,
                format_args!("{} is a symbolic link or reparse point", dir.display()),
            ));
        }
    }
    if !std::fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir()) {
        return Err(FlacExportError::InvalidOptions(format!(
            "{} is not a directory",
            path.display()
        )));
    }
    Ok(abs)
}

/// A validated final output path.
struct Destination {
    path: PathBuf,
    parent: PathBuf,
    file_name: String,
    overwrite: bool,
}

impl Destination {
    fn new(path: &Path, overwrite: bool) -> ExportResult<Self> {
        let abs = absolute(path)?;
        let file_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                FlacExportError::InvalidOptions(format!(
                    "{} has no UTF-8 file name",
                    path.display()
                ))
            })?
            .to_owned();
        let ext = Path::new(&file_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(ext.as_deref(), Some("mka" | "mkv")) {
            return Err(FlacExportError::InvalidOptions(format!(
                "{} must end in .mka or .mkv",
                path.display()
            )));
        }
        let parent = trusted_dir(abs.parent().unwrap_or(&abs))?;
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) if is_link(&meta) => {
                return Err(untrusted(path, "is a symbolic link or reparse point"));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(untrusted(path, "exists and is not a regular file"));
            }
            Ok(_) if !overwrite => {
                return Err(FlacExportError::DestinationExists(path.to_path_buf()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(path, e)),
        }
        Ok(Self {
            path: path.to_path_buf(),
            parent,
            file_name,
            overwrite,
        })
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A fresh sibling temporary file, removed on drop unless published.
struct TempFile {
    path: PathBuf,
    /// Held open so the published file is the one this export created.
    file: File,
    armed: bool,
}

impl TempFile {
    fn create(dest: &Destination) -> ExportResult<Self> {
        loop {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dest.parent.join(format!(
                ".{}.{}-{seq}.flac-export.tmp",
                dest.file_name,
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file,
                        armed: true,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io_err(&path, e)),
            }
        }
    }

    /// The muxer reopens the path by name, so confirm it is still our file.
    fn check_identity(&self) -> std::result::Result<(), String> {
        let held = self
            .file
            .metadata()
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let now = std::fs::symlink_metadata(&self.path)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        if is_link(&now) || !now.is_file() || !same_file(&held, &now) {
            return Err(format!(
                "{} was replaced while it was written",
                self.path.display()
            ));
        }
        Ok(())
    }

    fn sha256(&self) -> ExportResult<String> {
        self.check_identity()
            .map_err(|e| untrusted(&self.path, e))?;
        let mut file = File::open(&self.path).map_err(|e| io_err(&self.path, e))?;
        sha256_reader(&mut file)
            .map(|(_, hex)| hex)
            .map_err(|e| io_err(&self.path, e))
    }

    /// Moves the finished file to `dest`: a no-clobber hard link without
    /// `overwrite`, an atomic replacing rename with it.
    fn publish(mut self, dest: &Destination) -> std::result::Result<(), String> {
        self.check_identity()?;
        if dest.overwrite {
            if std::fs::symlink_metadata(&dest.path).is_ok_and(|m| is_link(&m)) {
                return Err(format!("{} became a link", dest.path.display()));
            }
            std::fs::rename(&self.path, &dest.path)
                .map_err(|e| format!("{}: {e}", dest.path.display()))?;
        } else {
            std::fs::hard_link(&self.path, &dest.path)
                .map_err(|e| format!("{}: {e}", dest.path.display()))?;
            // The published link stays even if the temporary name lingers.
            let _ = std::fs::remove_file(&self.path);
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(windows)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stem_file_names_are_sanitized_deterministically() {
        assert_eq!(stem_file_name("Keys 1 Rhodes"), "Keys_1_Rhodes.mka");
        assert_eq!(stem_file_name("Lead/Vox"), "Lead_Vox.mka");
        assert_eq!(stem_file_name("../etc"), "___etc.mka");
        assert_eq!(stem_file_name(""), "_.mka");
        assert_eq!(stem_file_name("Ünï"), "_n_.mka");
        assert_eq!(stem_file_name("con"), "con_.mka");
        assert_eq!(stem_file_name("COM7"), "COM7_.mka");
        assert_eq!(stem_file_name("COMX"), "COMX.mka");
        assert_eq!(stem_file_name(&"a".repeat(300)).len(), MAX_STEM_NAME + 4);
    }

    #[test]
    fn pcm16_matches_the_bounce_scale_at_the_rails() {
        assert_eq!(pcm16(-1.0), i16::MIN);
        assert_eq!(pcm16(1.0), i16::MAX);
        assert_eq!(pcm16(0.5), 16_384);
        assert_eq!(pcm16(-1.0 / 32768.), -1);
    }

    #[test]
    fn dropped_temp_files_are_removed() {
        let dir = std::env::temp_dir().join(format!(
            "daw_flac_export_unit_{}_{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = Destination::new(&dir.join("master.mka"), false).unwrap();
        let temp = TempFile::create(&dest).unwrap();
        let path = temp.path.clone();
        assert!(path.is_file());
        drop(temp);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }
}
