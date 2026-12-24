//! Explicit FLAC range import for [`Project`] takes through `mediaio`'s isolated
//! royalty-free software codec registry.

use std::fmt;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, CodecBackendId, CodecDirection, CodecError, CodecId, CodecRegistry,
};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{AudioStreamReader, StreamReaderOptions};
use timeline::time::Time;

use super::{Frame, Project, RATE};

const STEREO_CHANNELS: u16 = 2;
const PCM16_BYTES_PER_FRAME: usize =
    (STEREO_CHANNELS as usize) * AudioSampleFormat::I16.bytes_per_sample();

/// Half-open `[start, end)` source sample-frame range in an audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleRange {
    /// Inclusive first source sample frame (0-based from stream start).
    pub start: u64,
    /// Exclusive end source sample frame (must satisfy `end > start`).
    pub end: u64,
}

impl SampleRange {
    /// Constructs a half-open source sample range `[start, end)`.
    #[must_use]
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    /// Number of sample frames in `[start, end)`, or `None` when `end < start`.
    #[must_use]
    pub const fn frame_count(self) -> Option<u64> {
        self.end.checked_sub(self.start)
    }
}

/// Explicit request to import a half-open FLAC sample range from a media file
/// into a [`Project`] take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacTakeRequest<'a> {
    /// Path to the container/media file containing the FLAC audio stream.
    pub path: &'a Path,
    /// Container stream index of the target FLAC audio track.
    pub stream_index: usize,
    /// Half-open `[start, end)` source sample-frame range to retain.
    pub source_range: SampleRange,
    /// Absolute timeline destination for the imported take.
    pub destination: Time,
    /// Unique track name for the new take.
    pub track_name: &'a str,
    /// Caller-supplied decode safety limits bounding the scan.
    pub limits: DecodeLimits,
}

/// Metadata reported after a successful [`Project::import_flac_take`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlacTakeImportReport {
    /// Concrete `mediaio` codec backend that decoded the stream (software
    /// [`CodecBackendId::FfmpegRoyaltyFree`] via the isolated registry).
    pub backend: CodecBackendId,
    /// Backend version string reported by the isolated registry, if available.
    pub backend_version: Option<String>,
    /// Container stream index that was decoded.
    pub stream_index: usize,
    /// Decoded sample rate in Hz (`48_000`).
    pub sample_rate: u32,
    /// Decoded channel count (`2`).
    pub channels: u16,
    /// Half-open `[start, end)` source sample range copied into the take.
    pub source_range: SampleRange,
    /// Number of stereo sample frames copied into the take (`end - start`).
    pub copied_frames: usize,
    /// Total decoded sample frames scanned from the start of the stream.
    pub scanned_frames: u64,
}

/// Errors returned by [`Project::import_flac_take`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaTakeError {
    /// The requested `[start, end)` source range is empty, reversed, or exceeds platform bounds.
    InvalidRange(SampleRange),
    /// Project placement, naming, or capacity validation via `Project::added` failed.
    Project(String),
    /// Caller-supplied [`DecodeLimits`] were exceeded before or during scanning.
    LimitsExceeded(String),
    /// The path contains `..`, traverses a symbolic link or Windows reparse point,
    /// does not name a regular file, or changed while it was being opened.
    UntrustedPath(String),
    /// Opening, demuxing, or decoding the selected stream failed (including non-audio stream index).
    Media(CodecError),
    /// The selected audio stream is not FLAC.
    UnsupportedCodec(AudioCodec),
    /// The stream sample rate does not match the project rate (48 kHz).
    UnsupportedSampleRate { expected: u32, actual: u32 },
    /// The stream channel count is not stereo (2 channels).
    UnsupportedChannels { expected: u16, actual: u16 },
    /// A decoded sample in the requested range cannot be represented losslessly as PCM16.
    LossyNarrowing {
        frame: u64,
        channel: u16,
        format: AudioSampleFormat,
    },
    /// The stream ended before reaching `source_range.end`.
    EarlyEof {
        requested_end: u64,
        decoded_frames: u64,
    },
    /// The decoder produced a sample byte buffer not aligned to whole stereo frames.
    MisalignedAudio {
        byte_len: usize,
        bytes_per_frame: usize,
    },
}

impl fmt::Display for MediaTakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange(range) => {
                write!(
                    f,
                    "invalid source sample range [{}, {})",
                    range.start, range.end
                )
            }
            Self::Project(msg) => write!(f, "project validation failed: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "decode limits exceeded: {msg}"),
            Self::UntrustedPath(msg) => write!(f, "untrusted path: {msg}"),
            Self::Media(err) => write!(f, "media decode failed: {err}"),
            Self::UnsupportedCodec(codec) => {
                write!(f, "expected FLAC audio stream, got {codec}")
            }
            Self::UnsupportedSampleRate { expected, actual } => {
                write!(f, "expected {expected} Hz audio, got {actual} Hz")
            }
            Self::UnsupportedChannels { expected, actual } => {
                write!(f, "expected {expected} audio channels, got {actual}")
            }
            Self::LossyNarrowing {
                frame,
                channel,
                format,
            } => write!(
                f,
                "lossy PCM16 narrowing at frame {frame} channel {channel} ({format:?})"
            ),
            Self::EarlyEof {
                requested_end,
                decoded_frames,
            } => write!(
                f,
                "early EOF: requested end frame {requested_end}, stream decoded {decoded_frames} frames"
            ),
            Self::MisalignedAudio {
                byte_len,
                bytes_per_frame,
            } => write!(
                f,
                "misaligned audio buffer: {byte_len} bytes is not a multiple of {bytes_per_frame}"
            ),
        }
    }
}

impl std::error::Error for MediaTakeError {}

fn map_codec_error(err: CodecError) -> MediaTakeError {
    match err {
        CodecError::LimitsExceeded(msg) => MediaTakeError::LimitsExceeded(msg),
        other => MediaTakeError::Media(other),
    }
}

fn container_err(msg: String) -> MediaTakeError {
    MediaTakeError::Media(CodecError::Container(msg))
}

fn untrusted(path: &Path, why: impl fmt::Display) -> MediaTakeError {
    MediaTakeError::UntrustedPath(format!("{}: {why}", path.display()))
}

#[cfg(windows)]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// An open handle on a validated regular file and the path through which
/// FFmpeg opens that exact file without following path indirection.
struct PinnedFile {
    _file: File,
    open_path: PathBuf,
}

impl PinnedFile {
    /// Refuses empty paths, `..` components (checked before normalization),
    /// symbolic links or Windows reparse points at any path level, and anything
    /// other than a regular file, then opens the file and verifies that the
    /// open handle refers to the validated file.
    fn open(path: &Path) -> std::result::Result<Self, MediaTakeError> {
        if path.as_os_str().is_empty() {
            return Err(untrusted(path, "empty path"));
        }
        // Checked on the caller's path: on Windows `std::path::absolute` drops `..`.
        if path
            .components()
            .any(|c| c == Component::ParentDir || matches!(c, Component::Normal(s) if s == ".."))
        {
            return Err(untrusted(path, "contains a `..` component"));
        }
        let abs = std::path::absolute(path)
            .map_err(|e| container_err(format!("{}: {e}", path.display())))?;
        let chain: Vec<&Path> = abs
            .ancestors()
            .take_while(|dir| dir.parent().is_some())
            .collect();
        let mut checked = None;
        for &dir in chain.iter().rev() {
            let meta = std::fs::symlink_metadata(dir)
                .map_err(|e| container_err(format!("{}: {e}", dir.display())))?;
            if is_symlink_or_reparse(&meta) {
                return Err(untrusted(
                    path,
                    format_args!("{} is a symbolic link or reparse point", dir.display()),
                ));
            }
            checked = Some(meta);
        }
        let Some(meta) = checked.filter(std::fs::Metadata::is_file) else {
            return Err(untrusted(path, "not a regular file"));
        };
        let file = Self::open_handle(&abs)?;
        let held = file
            .metadata()
            .map_err(|e| container_err(format!("{}: {e}", abs.display())))?;
        if !held.is_file() || is_symlink_or_reparse(&held) || !same_file(&meta, &held) {
            return Err(untrusted(path, "changed while it was being opened"));
        }
        let open_path = Self::reopen_path(&file, abs)?;
        Ok(Self {
            _file: file,
            open_path,
        })
    }

    #[cfg(unix)]
    fn open_handle(abs: &Path) -> std::result::Result<File, MediaTakeError> {
        File::open(abs).map_err(|e| container_err(format!("{}: {e}", abs.display())))
    }

    /// Opens the reparse point itself rather than its target, and shares only
    /// reading, so the file cannot be written, renamed or deleted while pinned.
    #[cfg(windows)]
    fn open_handle(abs: &Path) -> std::result::Result<File, MediaTakeError> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(abs)
            .map_err(|e| container_err(format!("{}: {e}", abs.display())))
    }

    /// The kernel's link to the open file description: opening it yields the
    /// pinned inode even if the original path is replaced on disk.
    #[cfg(unix)]
    fn reopen_path(file: &File, _abs: PathBuf) -> std::result::Result<PathBuf, MediaTakeError> {
        use std::os::fd::AsRawFd;
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        let link = PathBuf::from(format!("{dir}/{}", file.as_raw_fd()));
        let via = std::fs::metadata(&link)
            .map_err(|e| container_err(format!("{}: {e}", link.display())))?;
        let held = file
            .metadata()
            .map_err(|e| container_err(format!("{}: {e}", link.display())))?;
        if !same_file(&via, &held) {
            return Err(container_err(format!(
                "{} does not reopen the pinned file",
                link.display()
            )));
        }
        Ok(link)
    }

    /// The share mode of the held handle keeps this path bound to the file.
    #[cfg(windows)]
    fn reopen_path(_file: &File, abs: PathBuf) -> std::result::Result<PathBuf, MediaTakeError> {
        Ok(abs)
    }
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// Stable Rust exposes no file ID on Windows; the reparse-point open and the
/// share mode guarantee the identity instead. Size and write time still catch
/// a swap between the check and the open.
#[cfg(windows)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

fn sample_to_exact_pcm16(
    format: AudioSampleFormat,
    bytes: &[u8],
    frame: u64,
    channel: u16,
) -> std::result::Result<i16, MediaTakeError> {
    match format {
        AudioSampleFormat::I16 => Ok(i16::from_le_bytes([bytes[0], bytes[1]])),
        AudioSampleFormat::U8 => Ok((i16::from(bytes[0]) - 128) << 8),
        AudioSampleFormat::I24 => {
            if bytes[0] != 0 {
                return Err(MediaTakeError::LossyNarrowing {
                    frame,
                    channel,
                    format,
                });
            }
            Ok(i16::from_le_bytes([bytes[1], bytes[2]]))
        }
        AudioSampleFormat::I32 => {
            let v = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if (v & 0xFFFF) != 0 {
                return Err(MediaTakeError::LossyNarrowing {
                    frame,
                    channel,
                    format,
                });
            }
            Ok((v >> 16) as i16)
        }
        AudioSampleFormat::F32 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if !v.is_finite() {
                return Err(MediaTakeError::LossyNarrowing {
                    frame,
                    channel,
                    format,
                });
            }
            let scaled = f64::from(v) * 32_768.0;
            if scaled.fract() != 0.0 || !(-32_768.0..=32_767.0).contains(&scaled) {
                return Err(MediaTakeError::LossyNarrowing {
                    frame,
                    channel,
                    format,
                });
            }
            Ok(scaled as i16)
        }
    }
}

fn append_exact_pcm16_frames(
    buf: &AudioBuffer,
    chunk_start: u64,
    local_start: usize,
    local_end: usize,
    out: &mut Vec<Frame>,
) -> std::result::Result<(), MediaTakeError> {
    let bps = buf.format.bytes_per_sample();
    let bpf = usize::from(STEREO_CHANNELS) * bps;
    for local_idx in local_start..local_end {
        let frame_idx = chunk_start + local_idx as u64;
        let offset = local_idx * bpf;
        let left =
            sample_to_exact_pcm16(buf.format, &buf.data[offset..offset + bps], frame_idx, 0)?;
        let right = sample_to_exact_pcm16(
            buf.format,
            &buf.data[offset + bps..offset + bpf],
            frame_idx,
            1,
        )?;
        out.push([left, right]);
    }
    Ok(())
}

impl Project {
    /// Imports a half-open `[start, end)` sample range from an explicit FLAC audio stream
    /// into a new stereo 48 kHz PCM16 take.
    ///
    /// Placement, track naming, and project capacity are validated through `Project::added`
    /// before opening the media file or collecting audio. The path must name a regular file
    /// with no `..` components, symbolic links, or Windows reparse points at any level, and
    /// is pinned by an open file handle so FFmpeg opens the validated file directly. The
    /// container is opened once through the isolated [`CodecRegistry::royalty_free_only`]
    /// software registry (never probing GPU/OS decoders), decoded sequentially from frame 0
    /// while bounded by `request.limits`, and published to the project only after the full
    /// requested range decodes losslessly. Any error leaves the project unchanged.
    pub fn import_flac_take(
        &mut self,
        request: FlacTakeRequest<'_>,
    ) -> std::result::Result<FlacTakeImportReport, MediaTakeError> {
        self.touch();
        let range = request.source_range;
        let frame_count_u64 = range
            .frame_count()
            .filter(|&n| n > 0)
            .ok_or(MediaTakeError::InvalidRange(range))?;
        let frame_count =
            usize::try_from(frame_count_u64).map_err(|_| MediaTakeError::InvalidRange(range))?;

        // Validate placement, duplicate names, and project capacity before opening media.
        let candidate = self
            .added(request.track_name, request.destination, frame_count)
            .map_err(MediaTakeError::Project)?;

        // Bound the scan up to `range.end` against caller limits before opening or allocating.
        request
            .limits
            .check_audio(STEREO_CHANNELS, RATE, range.end, PCM16_BYTES_PER_FRAME)
            .map_err(MediaTakeError::LimitsExceeded)?;

        // Pin the validated regular file so FFmpeg opens the verified identity directly.
        let pin = PinnedFile::open(request.path)?;

        let registry = CodecRegistry::royalty_free_only();
        let options = StreamReaderOptions {
            stream_index: Some(request.stream_index),
            policy: None,
            backend: None,
        };
        let mut reader = AudioStreamReader::open_with_registry(
            &registry,
            &pin.open_path,
            &request.limits,
            options,
        )
        .map_err(map_codec_error)?;

        let backend = reader.backend();
        let stream_index = reader.track().stream_index;
        let config = reader.config();
        if config.codec != AudioCodec::Flac {
            return Err(MediaTakeError::UnsupportedCodec(config.codec));
        }
        if config.sample_rate != RATE {
            return Err(MediaTakeError::UnsupportedSampleRate {
                expected: RATE,
                actual: config.sample_rate,
            });
        }
        if config.channels != STEREO_CHANNELS {
            return Err(MediaTakeError::UnsupportedChannels {
                expected: STEREO_CHANNELS,
                actual: config.channels,
            });
        }

        let mut buf = AudioBuffer {
            sample_rate: config.sample_rate,
            channels: config.channels,
            format: config.sample_format,
            data: Vec::new(),
        };
        let mut pcm = Vec::with_capacity(frame_count);
        let mut cursor: u64 = 0;

        while reader.read_audio_into(&mut buf).map_err(map_codec_error)? {
            if buf.sample_rate != RATE {
                return Err(MediaTakeError::UnsupportedSampleRate {
                    expected: RATE,
                    actual: buf.sample_rate,
                });
            }
            if buf.channels != STEREO_CHANNELS {
                return Err(MediaTakeError::UnsupportedChannels {
                    expected: STEREO_CHANNELS,
                    actual: buf.channels,
                });
            }
            let bytes_per_frame = usize::from(buf.channels) * buf.format.bytes_per_sample();
            if bytes_per_frame == 0 || !buf.data.len().is_multiple_of(bytes_per_frame) {
                return Err(MediaTakeError::MisalignedAudio {
                    byte_len: buf.data.len(),
                    bytes_per_frame,
                });
            }
            let chunk_frames = buf.data.len() / bytes_per_frame;
            if chunk_frames == 0 {
                continue;
            }
            let chunk_start = cursor;
            let chunk_end = cursor.checked_add(chunk_frames as u64).ok_or_else(|| {
                MediaTakeError::LimitsExceeded("decoded frame count overflow".into())
            })?;
            request
                .limits
                .check_audio(buf.channels, buf.sample_rate, chunk_end, bytes_per_frame)
                .map_err(MediaTakeError::LimitsExceeded)?;

            let overlap_start = chunk_start.max(range.start);
            let overlap_end = chunk_end.min(range.end);
            if overlap_start < overlap_end {
                let local_start = (overlap_start - chunk_start) as usize;
                let local_end = (overlap_end - chunk_start) as usize;
                append_exact_pcm16_frames(&buf, chunk_start, local_start, local_end, &mut pcm)?;
            }

            cursor = chunk_end;
            if cursor >= range.end {
                break;
            }
        }

        if pcm.len() != frame_count {
            return Err(MediaTakeError::EarlyEof {
                requested_end: range.end,
                decoded_frames: cursor,
            });
        }

        let backend_version = registry
            .backend_version(CodecId::Audio(AudioCodec::Flac), CodecDirection::Decode)
            .filter(|(id, _)| *id == backend)
            .map(|(_, ver)| ver);

        // Publish atomically only after complete lossless decoding.
        self.audio.push(pcm);
        self.data = candidate;

        Ok(FlacTakeImportReport {
            backend,
            backend_version,
            stream_index,
            sample_rate: RATE,
            channels: STEREO_CHANNELS,
            source_range: range,
            copied_frames: frame_count,
            scanned_frames: cursor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_range_frame_count_handles_valid_empty_and_reversed() {
        assert_eq!(SampleRange::new(4579, 9261).frame_count(), Some(4682));
        assert_eq!(SampleRange::new(10, 10).frame_count(), Some(0));
        assert_eq!(SampleRange::new(11, 10).frame_count(), None);
    }

    #[test]
    fn exact_pcm16_conversion_accepts_lossless_and_rejects_narrowing() {
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::I16, &i16::MIN.to_le_bytes(), 0, 0),
            Ok(i16::MIN)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::I16, &i16::MAX.to_le_bytes(), 0, 1),
            Ok(i16::MAX)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::U8, &[0], 1, 0),
            Ok(i16::MIN)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::U8, &[128], 1, 1),
            Ok(0)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::I24, &[0x00, 0x34, 0x12], 2, 0),
            Ok(0x1234)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::I24, &[0x01, 0x34, 0x12], 2, 1),
            Err(MediaTakeError::LossyNarrowing {
                frame: 2,
                channel: 1,
                format: AudioSampleFormat::I24,
            })
        );
        assert_eq!(
            sample_to_exact_pcm16(
                AudioSampleFormat::I32,
                &(i32::from(-12_345_i16) << 16).to_le_bytes(),
                3,
                0
            ),
            Ok(-12_345)
        );
        assert_eq!(
            sample_to_exact_pcm16(
                AudioSampleFormat::I32,
                &((i32::from(100_i16) << 16) | 0x0100).to_le_bytes(),
                3,
                1
            ),
            Err(MediaTakeError::LossyNarrowing {
                frame: 3,
                channel: 1,
                format: AudioSampleFormat::I32,
            })
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::F32, &(-1.0_f32).to_le_bytes(), 4, 0),
            Ok(i16::MIN)
        );
        assert_eq!(
            sample_to_exact_pcm16(AudioSampleFormat::F32, &(1.0_f32).to_le_bytes(), 4, 1),
            Err(MediaTakeError::LossyNarrowing {
                frame: 4,
                channel: 1,
                format: AudioSampleFormat::F32,
            })
        );
        assert_eq!(
            sample_to_exact_pcm16(
                AudioSampleFormat::F32,
                &(0.5_f32 / 32_768.0).to_le_bytes(),
                5,
                0
            ),
            Err(MediaTakeError::LossyNarrowing {
                frame: 5,
                channel: 0,
                format: AudioSampleFormat::F32,
            })
        );
    }

    #[test]
    fn pinned_file_preserves_identity_through_ffmpeg_open_after_path_replacement() {
        use mediaio::codec::AudioStreamConfig;
        use mediaio::pipeline::MediaStreamWriter;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "broadsword_daw_media_take_pin_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let registry = CodecRegistry::royalty_free_only();
        let write_flac = |path: &Path, sample: [i16; 2]| {
            let mut bytes = Vec::with_capacity(64 * 4);
            for _ in 0..64 {
                bytes.extend_from_slice(&sample[0].to_le_bytes());
                bytes.extend_from_slice(&sample[1].to_le_bytes());
            }
            let cfg = AudioStreamConfig::encode(
                AudioCodec::Flac,
                RATE,
                STEREO_CHANNELS,
                AudioSampleFormat::I16,
            );
            let mut writer = MediaStreamWriter::create_with_registry(
                &registry,
                path,
                Some("matroska"),
                None,
                Some(&cfg),
            )
            .expect("create FLAC writer");
            writer
                .write_audio(&AudioBuffer {
                    sample_rate: RATE,
                    channels: STEREO_CHANNELS,
                    format: AudioSampleFormat::I16,
                    data: bytes,
                })
                .expect("write FLAC audio");
            writer.finish().expect("finish FLAC file");
        };

        let first = dir.join("first.mkv");
        let second = dir.join("second.mkv");
        write_flac(&first, [1_234, -1_234]);
        write_flac(&second, [5_678, -5_678]);

        let pin = PinnedFile::open(&first).expect("pin validated regular file");

        let replaced = std::fs::rename(&second, &first);
        #[cfg(windows)]
        assert!(replaced.is_err(), "pinned file must not be replaceable");
        #[cfg(unix)]
        replaced.expect("rename over pinned path");

        let limits = DecodeLimits::standard_4k();
        let read_first_frame = |open_path: &Path| -> [i16; 2] {
            let mut reader = AudioStreamReader::open_with_registry(
                &registry,
                open_path,
                &limits,
                StreamReaderOptions {
                    stream_index: Some(0),
                    policy: None,
                    backend: None,
                },
            )
            .expect("open pinned path via FFmpeg");
            let mut buf = AudioBuffer {
                sample_rate: RATE,
                channels: STEREO_CHANNELS,
                format: AudioSampleFormat::I16,
                data: Vec::new(),
            };
            assert!(
                reader
                    .read_audio_into(&mut buf)
                    .expect("decode pinned FLAC")
            );
            let bps = buf.format.bytes_per_sample();
            let bpf = usize::from(STEREO_CHANNELS) * bps;
            assert!(buf.data.len() >= bpf);
            [
                sample_to_exact_pcm16(buf.format, &buf.data[..bps], 0, 0).expect("left"),
                sample_to_exact_pcm16(buf.format, &buf.data[bps..bpf], 0, 1).expect("right"),
            ]
        };

        assert_eq!(
            read_first_frame(&pin.open_path),
            [1_234, -1_234],
            "FFmpeg must decode the pinned file even after the original path was replaced"
        );

        #[cfg(unix)]
        {
            let third = dir.join("third.mkv");
            write_flac(&third, [9_012, -9_012]);
            std::fs::remove_file(&first).expect("remove replaced path");
            std::os::unix::fs::symlink(&third, &first).expect("symlink replaced path");
            assert_eq!(
                read_first_frame(&pin.open_path),
                [1_234, -1_234],
                "FFmpeg must still decode the pinned inode after the path became a symlink"
            );
            assert!(matches!(
                PinnedFile::open(&first),
                Err(MediaTakeError::UntrustedPath(_))
            ));
        }
    }
}
