//! Streaming export of an NLE edit to lossless FFV1 / optional stereo FLAC Matroska.
//!
//! [`MatroskaStreamSink`] implements [`FrameAudioSink`] so
//! [`crate::StreamingRenderPipeline`] can stream rendered frames and aligned
//! mixed audio directly into a royalty-free FFV1/FLAC `.mkv` container without
//! buffering whole reels in memory.
//!
//! Output is staged into a sibling temporary file created with
//! [`std::fs::OpenOptions::create_new`] and atomically renamed to the
//! destination path only on [`MatroskaStreamSink::finish`]. Dropping the sink
//! or encountering any error removes the staging file and leaves the
//! destination untouched.

use crate::{FrameAudioSink, RenderedFrame, StereoF32};
use mediaio::{
    audio::{AudioBuffer, AudioSampleFormat},
    codec::{
        AudioCodec, AudioStreamConfig, CodecBackendId, CodecRegistry, ColorMetadata, VideoCodec,
        VideoStreamConfig,
    },
    limits::DecodeLimits,
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use std::{
    ffi::OsString,
    fmt,
    fs::{self, OpenOptions},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 240;
const MIN_AUDIO_SAMPLE_RATE: u32 = 8_000;
const MAX_AUDIO_SAMPLE_RATE: u32 = 384_000;
const AUDIO_CHANNELS: u16 = 2;
const BT709_CODE: u8 = 1;
const STAGING_ATTEMPTS: usize = 64;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Configuration for streaming an edit into a lossless Matroska (`.mkv`) file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatroskaExportConfig {
    /// Output frame width in pixels (must be non-zero, even, and within codec limits).
    pub width: u32,
    /// Output frame height in pixels (must be non-zero, even, and within codec limits).
    pub height: u32,
    /// Output frame rate in frames per second (`1..=240`).
    ///
    /// Must match the timeline's frame rate when driven by
    /// [`crate::StreamingRenderPipeline`], because [`RenderedFrame`] does not
    /// carry the timeline frame rate.
    pub fps: u32,
    /// Optional stereo FLAC audio sample rate in Hz (`8_000..=384_000`).
    /// `None` exports a video-only FFV1 Matroska file.
    pub audio_sample_rate: Option<u32>,
}

impl MatroskaExportConfig {
    /// Creates an export configuration with FFV1 video and optional stereo FLAC audio.
    #[must_use]
    pub const fn new(width: u32, height: u32, fps: u32, audio_sample_rate: Option<u32>) -> Self {
        Self {
            width,
            height,
            fps,
            audio_sample_rate,
        }
    }

    /// Creates a video-only FFV1/Matroska export configuration.
    #[must_use]
    pub const fn video_only(width: u32, height: u32, fps: u32) -> Self {
        Self::new(width, height, fps, None)
    }

    /// Validates dimensions, frame rate, and optional audio sample rate.
    pub fn validate(&self) -> Result<(), MatroskaExportError> {
        if self.width == 0
            || self.height == 0
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err(MatroskaExportError::InvalidConfig(format!(
                "YUV420p export requires non-zero even dimensions, got {}x{}",
                self.width, self.height
            )));
        }
        DecodeLimits::standard_4k()
            .check_dimensions(self.width, self.height, 4)
            .map_err(MatroskaExportError::InvalidConfig)?;
        if !(MIN_FPS..=MAX_FPS).contains(&self.fps) {
            return Err(MatroskaExportError::InvalidConfig(format!(
                "frame rate {} outside {MIN_FPS}..={MAX_FPS}",
                self.fps
            )));
        }
        if let Some(rate) = self.audio_sample_rate
            && !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&rate)
        {
            return Err(MatroskaExportError::InvalidConfig(format!(
                "audio sample rate {rate} outside {MIN_AUDIO_SAMPLE_RATE}..={MAX_AUDIO_SAMPLE_RATE}"
            )));
        }
        Ok(())
    }
}

/// Errors produced while configuring, streaming, or finalizing a Matroska export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatroskaExportError {
    /// Export configuration failed validation (dimensions, frame rate, or sample rate).
    InvalidConfig(String),
    /// Output destination already exists on disk and will not be overwritten.
    DestinationExists(PathBuf),
    /// Output destination or one of its ancestors failed safety checks (empty path,
    /// `..` traversal, missing file name, symlink/reparse point, or non-directory ancestor).
    UnsafeDestination {
        /// Destination path supplied by the caller.
        path: PathBuf,
        /// Reason the destination was rejected.
        detail: String,
    },
    /// Rendered frame dimensions differed from the sink's configured dimensions.
    FrameDimensionsMismatch {
        /// Configured `(width, height)`.
        expected: (u32, u32),
        /// Received `(width, height)`.
        found: (u32, u32),
    },
    /// Rendered frame RGBA buffer byte length did not equal `width * height * 4`.
    RgbaLengthMismatch {
        /// Expected byte length.
        expected: usize,
        /// Actual byte length.
        found: usize,
    },
    /// Audio-enabled export received a frame with zero audio samples (for example,
    /// when [`crate::StreamingRenderPipeline::render`] was called with `mixer = None`).
    MissingAudio {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Sink's configured audio sample rate in Hz.
        sample_rate: u32,
    },
    /// Frame audio block length fell outside `floor(sample_rate / fps)..=ceil(sample_rate / fps)`.
    AudioBlockLengthMismatch {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Minimum allowed stereo sample frames for one video frame (`floor(sample_rate / fps)`).
        expected_min: usize,
        /// Maximum allowed stereo sample frames for one video frame (`ceil(sample_rate / fps)`).
        expected_max: usize,
        /// Actual stereo sample frames delivered on this video frame.
        found: usize,
        /// Sink's configured audio sample rate in Hz.
        sample_rate: u32,
        /// Sink's configured frame rate in frames per second.
        fps: u32,
    },
    /// Frame `audio_first_sample` did not match the cumulative stereo samples written so far.
    AudioSampleOffsetMismatch {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Expected `audio_first_sample` (equal to samples written before this frame).
        expected: u64,
        /// Actual `audio_first_sample` reported by the frame.
        found: u64,
    },
    /// Cumulative audio samples after this frame drifted outside
    /// `floor(frames * sample_rate / fps)..=ceil(frames * sample_rate / fps)`.
    AudioSampleCountMismatch {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Minimum allowed cumulative stereo samples (`floor(frames * sample_rate / fps)`).
        expected_min: u64,
        /// Maximum allowed cumulative stereo samples (`ceil(frames * sample_rate / fps)`).
        expected_max: u64,
        /// Actual cumulative stereo samples including this frame.
        found: u64,
        /// Sink's configured audio sample rate in Hz.
        sample_rate: u32,
        /// Sink's configured frame rate in frames per second.
        fps: u32,
    },
    /// Frame audio contained one or more `NaN` or infinite channel samples.
    NonFiniteAudio {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Number of non-finite channel samples found in the frame.
        count: u64,
    },
    /// Video-only export (`audio_sample_rate == None`) received non-empty audio samples.
    UnexpectedAudio {
        /// Output frame index of the offending frame.
        frame_index: u64,
        /// Number of unexpected stereo sample frames supplied.
        samples: usize,
    },
    /// Sink was already aborted by an earlier error or closed before this call.
    Aborted(String),
    /// Underlying media codec or muxer returned an error.
    Codec(String),
    /// Filesystem I/O error while validating, staging, or publishing output.
    Io(String),
}

impl fmt::Display for MatroskaExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid Matroska export config: {msg}"),
            Self::DestinationExists(path) => {
                write!(
                    f,
                    "refusing to overwrite existing destination: {}",
                    path.display()
                )
            }
            Self::UnsafeDestination { path, detail } => {
                write!(f, "unsafe export destination {}: {detail}", path.display())
            }
            Self::FrameDimensionsMismatch { expected, found } => write!(
                f,
                "rendered frame dimensions {}x{} do not match export config {}x{}",
                found.0, found.1, expected.0, expected.1
            ),
            Self::RgbaLengthMismatch { expected, found } => write!(
                f,
                "rendered frame RGBA byte length {found} does not match expected {expected}"
            ),
            Self::MissingAudio {
                frame_index,
                sample_rate,
            } => write!(
                f,
                "frame {frame_index} supplied no audio samples for {sample_rate} Hz audio export"
            ),
            Self::AudioBlockLengthMismatch {
                frame_index,
                expected_min,
                expected_max,
                found,
                sample_rate,
                fps,
            } => {
                if expected_min == expected_max {
                    write!(
                        f,
                        "frame {frame_index} audio block length {found} does not match expected {expected_min} sample(s) for {sample_rate} Hz at {fps} fps"
                    )
                } else {
                    write!(
                        f,
                        "frame {frame_index} audio block length {found} does not match expected {expected_min}..={expected_max} sample(s) for {sample_rate} Hz at {fps} fps"
                    )
                }
            }
            Self::AudioSampleOffsetMismatch {
                frame_index,
                expected,
                found,
            } => write!(
                f,
                "frame {frame_index} audio_first_sample {found} does not match expected offset {expected}"
            ),
            Self::AudioSampleCountMismatch {
                frame_index,
                expected_min,
                expected_max,
                found,
                sample_rate,
                fps,
            } => {
                if expected_min == expected_max {
                    write!(
                        f,
                        "frame {frame_index} cumulative audio samples {found} does not match expected {expected_min} for {sample_rate} Hz at {fps} fps"
                    )
                } else {
                    write!(
                        f,
                        "frame {frame_index} cumulative audio samples {found} outside expected {expected_min}..={expected_max} for {sample_rate} Hz at {fps} fps"
                    )
                }
            }
            Self::NonFiniteAudio { frame_index, count } => write!(
                f,
                "frame {frame_index} contains {count} non-finite audio sample(s)"
            ),
            Self::UnexpectedAudio {
                frame_index,
                samples,
            } => write!(
                f,
                "frame {frame_index} supplied {samples} audio sample(s) to a video-only export"
            ),
            Self::Aborted(reason) => write!(f, "Matroska export already aborted: {reason}"),
            Self::Codec(msg) => write!(f, "Matroska codec error: {msg}"),
            Self::Io(msg) => write!(f, "Matroska export I/O error: {msg}"),
        }
    }
}

impl std::error::Error for MatroskaExportError {}

/// Summary returned by [`MatroskaStreamSink::finish`] after the file is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatroskaExportReport {
    /// Destination path requested by the caller.
    pub output_path: PathBuf,
    /// Size of the finalized `.mkv` file on disk in bytes.
    pub output_bytes: u64,
    /// Output frame width in pixels.
    pub width: u32,
    /// Output frame height in pixels.
    pub height: u32,
    /// Output frame rate in frames per second.
    pub fps: u32,
    /// Stereo FLAC sample rate in Hz, or `None` for video-only exports.
    pub audio_sample_rate: Option<u32>,
    /// Number of video frames encoded and muxed.
    pub video_frames: u64,
    /// Number of stereo audio sample frames encoded and muxed.
    pub audio_samples: u64,
    /// Number of channel samples exceeding `[-1.0, 1.0]` before PCM16 clamping
    /// (matches [`crate::MixStats::clipped`]).
    pub audio_clipped_samples: u64,
    /// Codec backend used to encode video (always [`CodecBackendId::FfmpegRoyaltyFree`]).
    pub video_backend: CodecBackendId,
    /// Codec backend used to encode audio when enabled.
    pub audio_backend: Option<CodecBackendId>,
}

/// Guard that removes a newly created sibling staging file unless disarmed.
struct StagingGuard {
    path: Option<PathBuf>,
}

impl StagingGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(mut self) -> PathBuf {
        self.path.take().unwrap_or_default()
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Streams [`RenderedFrame`] pictures and stereo audio to a lossless FFV1/FLAC
/// Matroska file via [`CodecRegistry::royalty_free_only`].
pub struct MatroskaStreamSink {
    config: MatroskaExportConfig,
    output_path: PathBuf,
    destination: PathBuf,
    staging_path: Option<PathBuf>,
    writer: Option<MediaStreamWriter>,
    video_backend: CodecBackendId,
    audio_backend: Option<CodecBackendId>,
    video_scratch: VideoFrame,
    audio_scratch: AudioBuffer,
    video_frames: u64,
    audio_samples: u64,
    audio_clipped_samples: u64,
    aborted: Option<String>,
}

impl MatroskaStreamSink {
    /// Validates `config` and `path`, allocates a sibling staging file, and
    /// opens an FFV1 (+ optional stereo FLAC) Matroska writer through
    /// [`CodecRegistry::royalty_free_only`].
    ///
    /// Missing parent directories of `path` are created at `create()` time and
    /// remain on disk even if opening the writer or codecs subsequently fails.
    /// Rejecting any symbolic link (or Windows reparse point) on `path` or any
    /// ancestor directory is intentional to prevent symlink-following writes.
    ///
    /// When driven by [`crate::StreamingRenderPipeline`], `config.fps` must
    /// match the timeline's frame rate.
    pub fn create(
        path: impl AsRef<Path>,
        config: MatroskaExportConfig,
    ) -> Result<Self, MatroskaExportError> {
        config.validate()?;
        let output_path = path.as_ref().to_path_buf();
        let destination = validate_and_prepare_destination(&output_path)?;
        let staging = StagingGuard::new(create_sibling_staging_file(&destination)?);

        let mut video_cfg =
            VideoStreamConfig::encode(VideoCodec::Ffv1, config.width, config.height, config.fps);
        video_cfg.color = Some(ColorMetadata {
            primaries: Some(BT709_CODE),
            transfer: Some(BT709_CODE),
            matrix: Some(BT709_CODE),
            full_range: Some(false),
        });

        let audio_cfg = config.audio_sample_rate.map(|sample_rate| {
            AudioStreamConfig::encode(
                AudioCodec::Flac,
                sample_rate,
                AUDIO_CHANNELS,
                AudioSampleFormat::I16,
            )
        });

        let registry = CodecRegistry::royalty_free_only();
        let writer = MediaStreamWriter::create_with_registry(
            &registry,
            staging.path(),
            Some("matroska"),
            Some(&video_cfg),
            audio_cfg.as_ref(),
        )
        .map_err(|e| MatroskaExportError::Codec(e.to_string()))?;

        let video_backend = writer.video_backend().ok_or_else(|| {
            MatroskaExportError::Codec("video stream opened without a backend".into())
        })?;
        let audio_backend = writer.audio_backend();
        if config.audio_sample_rate.is_some() && audio_backend.is_none() {
            return Err(MatroskaExportError::Codec(
                "audio stream opened without a backend".into(),
            ));
        }

        let width = config.width as usize;
        let height = config.height as usize;
        let (cw, ch) = VideoFrame::chroma_dimensions(config.width, config.height);
        let chroma_len = (cw as usize) * (ch as usize);
        let video_scratch = VideoFrame {
            width: config.width,
            height: config.height,
            y: vec![0u8; width * height],
            u: vec![0u8; chroma_len],
            v: vec![0u8; chroma_len],
            pts: 0,
        };
        let audio_scratch = AudioBuffer {
            sample_rate: config.audio_sample_rate.unwrap_or(0),
            channels: AUDIO_CHANNELS,
            format: AudioSampleFormat::I16,
            data: Vec::new(),
        };

        Ok(Self {
            config,
            output_path,
            destination,
            staging_path: Some(staging.disarm()),
            writer: Some(writer),
            video_backend,
            audio_backend,
            video_scratch,
            audio_scratch,
            video_frames: 0,
            audio_samples: 0,
            audio_clipped_samples: 0,
            aborted: None,
        })
    }

    /// Returns the export configuration this sink was created with.
    #[must_use]
    pub const fn config(&self) -> MatroskaExportConfig {
        self.config
    }

    /// Returns the destination path requested by the caller.
    #[must_use]
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Returns the codec backend used for the FFV1 video stream.
    #[must_use]
    pub const fn video_backend(&self) -> CodecBackendId {
        self.video_backend
    }

    /// Returns the codec backend used for the stereo FLAC audio stream, or
    /// `None` for video-only exports.
    #[must_use]
    pub const fn audio_backend(&self) -> Option<CodecBackendId> {
        self.audio_backend
    }

    /// Returns the number of video frames encoded so far.
    #[must_use]
    pub const fn video_frames_written(&self) -> u64 {
        self.video_frames
    }

    /// Returns the number of stereo audio sample frames encoded so far.
    #[must_use]
    pub const fn audio_samples_written(&self) -> u64 {
        self.audio_samples
    }

    /// Returns the number of audio channel samples exceeding `[-1.0, 1.0]`
    /// before PCM16 clamping so far.
    #[must_use]
    pub const fn audio_clipped_samples(&self) -> u64 {
        self.audio_clipped_samples
    }

    /// Validates, converts, and encodes one rendered video frame and its aligned audio block.
    ///
    /// On any error, the writer is immediately closed and the sibling staging file is
    /// removed so no partial output can be published.
    pub fn write_rendered_frame(
        &mut self,
        frame: &RenderedFrame<'_>,
    ) -> Result<(), MatroskaExportError> {
        if let Some(reason) = &self.aborted {
            return Err(MatroskaExportError::Aborted(reason.clone()));
        }
        if (frame.width, frame.height) != (self.config.width, self.config.height) {
            let err = MatroskaExportError::FrameDimensionsMismatch {
                expected: (self.config.width, self.config.height),
                found: (frame.width, frame.height),
            };
            self.abort_now(&err);
            return Err(err);
        }
        let expected_rgba = (self.config.width as usize) * (self.config.height as usize) * 4;
        if frame.rgba.len() != expected_rgba {
            let err = MatroskaExportError::RgbaLengthMismatch {
                expected: expected_rgba,
                found: frame.rgba.len(),
            };
            self.abort_now(&err);
            return Err(err);
        }

        let frame_clipped = if let Some(rate) = self.config.audio_sample_rate {
            if let Err(err) = validate_audio_block(
                frame.index,
                frame.audio_first_sample,
                frame.audio.len(),
                self.video_frames,
                self.audio_samples,
                rate,
                self.config.fps,
            ) {
                self.abort_now(&err);
                return Err(err);
            }
            match stereo_f32_to_pcm16_le_into(
                frame.audio,
                frame.index,
                &mut self.audio_scratch.data,
            ) {
                Ok(clipped) => clipped,
                Err(err) => {
                    self.abort_now(&err);
                    return Err(err);
                }
            }
        } else {
            if !frame.audio.is_empty() {
                let err = MatroskaExportError::UnexpectedAudio {
                    frame_index: frame.index,
                    samples: frame.audio.len(),
                };
                self.abort_now(&err);
                return Err(err);
            }
            0
        };

        let Ok(pts) = i64::try_from(self.video_frames) else {
            let err = MatroskaExportError::Codec("video frame index overflow".into());
            self.abort_now(&err);
            return Err(err);
        };

        rgba8_to_yuv420_bt709_limited_into(frame.rgba, &mut self.video_scratch);
        self.video_scratch.pts = pts;

        let Some(writer) = self.writer.as_mut() else {
            let err = MatroskaExportError::Aborted("writer already closed".into());
            self.abort_now(&err);
            return Err(err);
        };

        if let Err(e) = writer.write_video_frame(&self.video_scratch) {
            let err = MatroskaExportError::Codec(e.to_string());
            self.abort_now(&err);
            return Err(err);
        }
        if self.config.audio_sample_rate.is_some()
            && let Err(e) = writer.write_audio(&self.audio_scratch)
        {
            let err = MatroskaExportError::Codec(e.to_string());
            self.abort_now(&err);
            return Err(err);
        }

        self.video_frames += 1;
        self.audio_samples += frame.audio.len() as u64;
        self.audio_clipped_samples += frame_clipped;
        Ok(())
    }

    /// Flushes encoders, writes the Matroska trailer, and atomically renames the
    /// staged file to the destination path.
    ///
    /// Callers must drop the sink rather than calling `finish()` after
    /// [`crate::StreamingRenderPipeline::render`] returns `Err`: errors raised
    /// inside the pipeline before reaching this sink (such as an unbound media
    /// asset) do not abort the sink, so calling `finish()` would publish a
    /// truncated file instead of cleaning up the staging file.
    pub fn finish(mut self) -> Result<MatroskaExportReport, MatroskaExportError> {
        if let Some(reason) = self.aborted.take() {
            return Err(MatroskaExportError::Aborted(reason));
        }
        let writer = self
            .writer
            .take()
            .ok_or_else(|| MatroskaExportError::Aborted("writer already closed".into()))?;
        writer
            .finish()
            .map_err(|e| MatroskaExportError::Codec(e.to_string()))?;

        reject_existing_or_link(&self.destination, &self.output_path)?;

        let staging = self
            .staging_path
            .take()
            .ok_or_else(|| MatroskaExportError::Aborted("staging file missing".into()))?;
        if let Err(e) = fs::rename(&staging, &self.destination) {
            let _ = fs::remove_file(&staging);
            return Err(MatroskaExportError::Io(format!(
                "renaming {} to {}: {e}",
                staging.display(),
                self.output_path.display()
            )));
        }

        let output_bytes = fs::metadata(&self.destination)
            .map_err(|e| {
                MatroskaExportError::Io(format!(
                    "reading metadata for {}: {e}",
                    self.output_path.display()
                ))
            })?
            .len();

        Ok(MatroskaExportReport {
            output_path: self.output_path.clone(),
            output_bytes,
            width: self.config.width,
            height: self.config.height,
            fps: self.config.fps,
            audio_sample_rate: self.config.audio_sample_rate,
            video_frames: self.video_frames,
            audio_samples: self.audio_samples,
            audio_clipped_samples: self.audio_clipped_samples,
            video_backend: self.video_backend,
            audio_backend: self.audio_backend,
        })
    }

    fn abort_now(&mut self, err: &MatroskaExportError) {
        self.aborted = Some(err.to_string());
        // Drop the writer first so FFmpeg closes the file handle before removal (critical on Windows).
        self.writer = None;
        if let Some(temp) = self.staging_path.take() {
            let _ = fs::remove_file(temp);
        }
    }
}

impl FrameAudioSink for MatroskaStreamSink {
    fn write_frame(&mut self, frame: &RenderedFrame<'_>) -> Result<(), String> {
        self.write_rendered_frame(frame).map_err(|e| e.to_string())
    }
}

impl Drop for MatroskaStreamSink {
    fn drop(&mut self) {
        // Drop the writer first so the underlying OS handle is closed before unlinking.
        self.writer = None;
        if let Some(temp) = self.staging_path.take() {
            let _ = fs::remove_file(temp);
        }
    }
}

#[cfg(windows)]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn reject_existing_or_link(abs: &Path, display_path: &Path) -> Result<(), MatroskaExportError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                Err(MatroskaExportError::UnsafeDestination {
                    path: display_path.to_path_buf(),
                    detail: "destination is a symbolic link or reparse point".into(),
                })
            } else {
                Err(MatroskaExportError::DestinationExists(
                    display_path.to_path_buf(),
                ))
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(MatroskaExportError::Io(format!(
            "inspecting destination {}: {e}",
            display_path.display()
        ))),
    }
}

fn validate_and_prepare_destination(path: &Path) -> Result<PathBuf, MatroskaExportError> {
    if path.as_os_str().is_empty() {
        return Err(MatroskaExportError::UnsafeDestination {
            path: path.to_path_buf(),
            detail: "destination path is empty".into(),
        });
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(MatroskaExportError::UnsafeDestination {
            path: path.to_path_buf(),
            detail: "destination path contains a `..` component".into(),
        });
    }
    if path.file_name().is_none() {
        return Err(MatroskaExportError::UnsafeDestination {
            path: path.to_path_buf(),
            detail: "destination path has no file name".into(),
        });
    }

    let abs = std::path::absolute(path).map_err(|e| {
        MatroskaExportError::Io(format!("resolving destination {}: {e}", path.display()))
    })?;
    reject_existing_or_link(&abs, path)?;

    let Some(parent) = abs.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(MatroskaExportError::UnsafeDestination {
            path: path.to_path_buf(),
            detail: "destination path has no parent directory".into(),
        });
    };

    let mut parent_exists = false;
    for ancestor in parent.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(MatroskaExportError::UnsafeDestination {
                        path: path.to_path_buf(),
                        detail: format!(
                            "ancestor {} is a symbolic link or reparse point",
                            ancestor.display()
                        ),
                    });
                }
                if !meta.is_dir() {
                    return Err(MatroskaExportError::UnsafeDestination {
                        path: path.to_path_buf(),
                        detail: format!("ancestor {} is not a directory", ancestor.display()),
                    });
                }
                if ancestor == parent {
                    parent_exists = true;
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(MatroskaExportError::Io(format!(
                    "inspecting ancestor {}: {e}",
                    ancestor.display()
                )));
            }
        }
    }

    if !parent_exists {
        fs::create_dir_all(parent).map_err(|e| {
            MatroskaExportError::Io(format!(
                "creating parent directory {}: {e}",
                parent.display()
            ))
        })?;
        let meta = fs::symlink_metadata(parent).map_err(|e| {
            MatroskaExportError::Io(format!(
                "inspecting parent directory {}: {e}",
                parent.display()
            ))
        })?;
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(MatroskaExportError::UnsafeDestination {
                path: path.to_path_buf(),
                detail: format!("parent {} is not a real directory", parent.display()),
            });
        }
    }

    Ok(abs)
}

fn create_sibling_staging_file(destination: &Path) -> Result<PathBuf, MatroskaExportError> {
    let parent = destination
        .parent()
        .ok_or_else(|| MatroskaExportError::UnsafeDestination {
            path: destination.to_path_buf(),
            detail: "destination path has no parent directory".into(),
        })?;
    let base_name =
        destination
            .file_name()
            .ok_or_else(|| MatroskaExportError::UnsafeDestination {
                path: destination.to_path_buf(),
                detail: "destination path has no file name".into(),
            })?;
    let pid = std::process::id();

    for _ in 0..STAGING_ATTEMPTS {
        let seq = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(base_name);
        name.push(format!(".nle-export-{pid}-{seq}.tmp"));
        let candidate = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                drop(file);
                return Ok(candidate);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(MatroskaExportError::Io(format!(
                    "creating staging file {}: {e}",
                    candidate.display()
                )));
            }
        }
    }

    Err(MatroskaExportError::Io(format!(
        "could not allocate unique sibling staging file in {}",
        parent.display()
    )))
}

/// Converts straight sRGB8 RGBA pixels to BT.709 limited-range YUV420p with 2x2
/// chroma averaging (`(sum + 2) / 4`), matching `movie.rs:266-281`.
fn rgba8_to_yuv420_bt709_limited_into(rgba: &[u8], out: &mut VideoFrame) {
    let width = out.width as usize;
    let half_width = width / 2;
    for (ci, (u_slot, v_slot)) in out.u.iter_mut().zip(out.v.iter_mut()).enumerate() {
        let base = (ci / half_width) * width * 2 + (ci % half_width) * 2;
        let mut cb = 0u16;
        let mut cr = 0u16;
        for yi in [base, base + 1, base + width, base + width + 1] {
            let px = yi * 4;
            let (y, u, v) = rgb_to_yuv_bt709_limited(rgba[px], rgba[px + 1], rgba[px + 2]);
            out.y[yi] = y;
            cb += u16::from(u);
            cr += u16::from(v);
        }
        *u_slot = ((cb + 2) / 4) as u8;
        *v_slot = ((cr + 2) / 4) as u8;
    }
}

/// Validates that an incoming audio block matches the sink's configured sample
/// rate, frame cadence, sample continuity, and cumulative sample budget before
/// any video or audio is written for the frame.
fn validate_audio_block(
    frame_index: u64,
    audio_first_sample: u64,
    block_len: usize,
    video_frames_written: u64,
    audio_samples_written: u64,
    sample_rate: u32,
    fps: u32,
) -> Result<(), MatroskaExportError> {
    if block_len == 0 {
        return Err(MatroskaExportError::MissingAudio {
            frame_index,
            sample_rate,
        });
    }

    let min_len = (sample_rate / fps) as usize;
    let max_len = sample_rate.div_ceil(fps) as usize;
    if !(min_len..=max_len).contains(&block_len) {
        return Err(MatroskaExportError::AudioBlockLengthMismatch {
            frame_index,
            expected_min: min_len,
            expected_max: max_len,
            found: block_len,
            sample_rate,
            fps,
        });
    }

    if audio_first_sample != audio_samples_written {
        return Err(MatroskaExportError::AudioSampleOffsetMismatch {
            frame_index,
            expected: audio_samples_written,
            found: audio_first_sample,
        });
    }

    let next_frames = u128::from(video_frames_written) + 1;
    let expected_num = next_frames * u128::from(sample_rate);
    let fps_u128 = u128::from(fps);
    let min_total = expected_num / fps_u128;
    let max_total = expected_num.div_ceil(fps_u128);
    let next_total = u128::from(audio_samples_written) + (block_len as u128);
    if !(min_total..=max_total).contains(&next_total) {
        return Err(MatroskaExportError::AudioSampleCountMismatch {
            frame_index,
            expected_min: u64::try_from(min_total).unwrap_or(u64::MAX),
            expected_max: u64::try_from(max_total).unwrap_or(u64::MAX),
            found: u64::try_from(next_total).unwrap_or(u64::MAX),
            sample_rate,
            fps,
        });
    }

    if audio_samples_written
        .checked_add(block_len as u64)
        .is_none()
    {
        return Err(MatroskaExportError::Codec(
            "audio sample counter overflow".into(),
        ));
    }

    Ok(())
}

/// Validates finiteness of all stereo samples and converts them to interleaved
/// little-endian PCM16, returning the clipped channel count matching
/// `audio_mix.rs:278-287`.
fn stereo_f32_to_pcm16_le_into(
    samples: &[StereoF32],
    frame_index: u64,
    out: &mut Vec<u8>,
) -> Result<u64, MatroskaExportError> {
    let non_finite = samples
        .iter()
        .flatten()
        .filter(|&&v| !v.is_finite())
        .count() as u64;
    if non_finite > 0 {
        return Err(MatroskaExportError::NonFiniteAudio {
            frame_index,
            count: non_finite,
        });
    }

    out.clear();
    let needed = samples.len().saturating_mul(4);
    if out.capacity() < needed {
        out.reserve(needed - out.len());
    }

    let mut clipped = 0u64;
    for &[left, right] in samples {
        for v in [left, right] {
            if v.abs() > 1.0 {
                clipped += 1;
            }
            let q = (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            out.extend_from_slice(&q.to_le_bytes());
        }
    }
    Ok(clipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "nle_stream_export_unit_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn config_validation_rejects_bad_dimensions_fps_and_rates() {
        assert!(
            MatroskaExportConfig::new(64, 36, 24, Some(48_000))
                .validate()
                .is_ok()
        );
        assert!(
            MatroskaExportConfig::video_only(64, 36, 24)
                .validate()
                .is_ok()
        );

        for bad in [
            MatroskaExportConfig::new(0, 36, 24, None),
            MatroskaExportConfig::new(64, 0, 24, None),
            MatroskaExportConfig::new(63, 36, 24, None),
            MatroskaExportConfig::new(64, 35, 24, None),
            MatroskaExportConfig::new(64, 36, 0, None),
            MatroskaExportConfig::new(64, 36, 241, None),
            MatroskaExportConfig::new(64, 36, 24, Some(0)),
            MatroskaExportConfig::new(64, 36, 24, Some(7_999)),
            MatroskaExportConfig::new(64, 36, 24, Some(384_001)),
            MatroskaExportConfig::new(16_384, 16_384, 24, None),
        ] {
            assert!(
                matches!(bad.validate(), Err(MatroskaExportError::InvalidConfig(_))),
                "expected InvalidConfig for {bad:?}"
            );
        }
    }

    #[test]
    fn rgba_to_yuv420_averages_2x2_chroma_with_rounding() {
        let pixels = [
            [10u8, 20, 30, 255],
            [200, 100, 50, 255],
            [30, 220, 110, 255],
            [240, 240, 240, 255],
        ];
        let mut rgba = Vec::with_capacity(16);
        for p in pixels {
            rgba.extend_from_slice(&p);
        }
        let mut frame = VideoFrame {
            width: 2,
            height: 2,
            y: vec![0; 4],
            u: vec![0; 1],
            v: vec![0; 1],
            pts: 0,
        };
        rgba8_to_yuv420_bt709_limited_into(&rgba, &mut frame);

        let mut cb = 0u16;
        let mut cr = 0u16;
        for (i, p) in pixels.iter().enumerate() {
            let (y, u, v) = rgb_to_yuv_bt709_limited(p[0], p[1], p[2]);
            assert_eq!(frame.y[i], y);
            cb += u16::from(u);
            cr += u16::from(v);
        }
        assert_eq!(frame.u[0], ((cb + 2) / 4) as u8);
        assert_eq!(frame.v[0], ((cr + 2) / 4) as u8);
    }

    #[test]
    fn pcm16_conversion_matches_audio_mix_and_rejects_non_finite_before_mutating() {
        let mut out = vec![0xAAu8; 4];
        let bad = [[0.25, f32::NAN], [f32::INFINITY, -0.5]];
        let err = stereo_f32_to_pcm16_le_into(&bad, 7, &mut out).unwrap_err();
        assert_eq!(
            err,
            MatroskaExportError::NonFiniteAudio {
                frame_index: 7,
                count: 2
            }
        );
        // Output buffer must not be modified when rejected.
        assert_eq!(out, vec![0xAAu8; 4]);

        let samples = [[0.0, 0.5], [-1.5, 1.25], [-1.0, 1.0]];
        let clipped = stereo_f32_to_pcm16_le_into(&samples, 0, &mut out).unwrap();
        assert_eq!(clipped, 2);
        let (chunks, rem) = out.as_chunks::<4>();
        assert!(rem.is_empty());
        let decoded: Vec<[i16; 2]> = chunks
            .iter()
            .map(|c| {
                [
                    i16::from_le_bytes([c[0], c[1]]),
                    i16::from_le_bytes([c[2], c[3]]),
                ]
            })
            .collect();
        let expected: Vec<[i16; 2]> = samples
            .iter()
            .map(|f| f.map(|v| (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16))
            .collect();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn destination_validation_rejects_existing_file_and_parent_traversal() {
        let dir = unique_temp_dir("dest");
        let _cleanup = DirCleanup(dir.clone());
        let existing = dir.join("already.mkv");
        fs::write(&existing, b"keep").unwrap();

        assert!(matches!(
            validate_and_prepare_destination(&existing),
            Err(MatroskaExportError::DestinationExists(_))
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"keep");

        let traversal = dir.join("sub").join("..").join("escape.mkv");
        assert!(matches!(
            validate_and_prepare_destination(&traversal),
            Err(MatroskaExportError::UnsafeDestination { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn destination_validation_rejects_symlinks_and_dangling_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = unique_temp_dir("symlink");
        let _cleanup = DirCleanup(dir.clone());
        let target = dir.join("target.mkv");
        fs::write(&target, b"real").unwrap();

        let live_link = dir.join("live_link.mkv");
        symlink(&target, &live_link).unwrap();
        assert!(matches!(
            validate_and_prepare_destination(&live_link),
            Err(MatroskaExportError::UnsafeDestination { .. })
        ));

        let dangling_link = dir.join("dangling_link.mkv");
        symlink(dir.join("missing.mkv"), &dangling_link).unwrap();
        assert!(matches!(
            validate_and_prepare_destination(&dangling_link),
            Err(MatroskaExportError::UnsafeDestination { .. })
        ));

        let real_sub = dir.join("real_sub");
        fs::create_dir(&real_sub).unwrap();
        let linked_dir = dir.join("linked_sub");
        symlink(&real_sub, &linked_dir).unwrap();
        assert!(matches!(
            validate_and_prepare_destination(&linked_dir.join("out.mkv")),
            Err(MatroskaExportError::UnsafeDestination { .. })
        ));
    }

    #[test]
    fn audio_validation_rejects_empty_block() {
        assert_eq!(
            validate_audio_block(0, 0, 0, 0, 0, 48_000, 30),
            Err(MatroskaExportError::MissingAudio {
                frame_index: 0,
                sample_rate: 48_000,
            })
        );
        assert_eq!(
            validate_audio_block(3, 4_800, 0, 3, 4_800, 48_000, 30),
            Err(MatroskaExportError::MissingAudio {
                frame_index: 3,
                sample_rate: 48_000,
            })
        );
    }

    #[test]
    fn audio_validation_rejects_wrong_block_size() {
        // 44.1 kHz @ 30 fps (1470 samples) fed into a 48 kHz @ 30 fps sink (expects 1600).
        assert_eq!(
            validate_audio_block(0, 0, 1_470, 0, 0, 48_000, 30),
            Err(MatroskaExportError::AudioBlockLengthMismatch {
                frame_index: 0,
                expected_min: 1_600,
                expected_max: 1_600,
                found: 1_470,
                sample_rate: 48_000,
                fps: 30,
            })
        );

        // Non-integer 44.1 kHz @ 24 fps allows 1837 or 1838 samples, never 1836 or 1839.
        assert_eq!(
            validate_audio_block(0, 0, 1_836, 0, 0, 44_100, 24),
            Err(MatroskaExportError::AudioBlockLengthMismatch {
                frame_index: 0,
                expected_min: 1_837,
                expected_max: 1_838,
                found: 1_836,
                sample_rate: 44_100,
                fps: 24,
            })
        );
        assert_eq!(
            validate_audio_block(0, 0, 1_839, 0, 0, 44_100, 24),
            Err(MatroskaExportError::AudioBlockLengthMismatch {
                frame_index: 0,
                expected_min: 1_837,
                expected_max: 1_838,
                found: 1_839,
                sample_rate: 44_100,
                fps: 24,
            })
        );
    }

    #[test]
    fn audio_validation_rejects_sample_offset_discontinuity() {
        // Non-zero initial offset (relative offset must start at 0).
        assert_eq!(
            validate_audio_block(0, 1_600, 1_600, 0, 0, 48_000, 30),
            Err(MatroskaExportError::AudioSampleOffsetMismatch {
                frame_index: 0,
                expected: 0,
                found: 1_600,
            })
        );
        // Gap on a subsequent frame.
        assert_eq!(
            validate_audio_block(2, 3_201, 1_600, 2, 3_200, 48_000, 30),
            Err(MatroskaExportError::AudioSampleOffsetMismatch {
                frame_index: 2,
                expected: 3_200,
                found: 3_201,
            })
        );
        // Overlap on a subsequent frame.
        assert_eq!(
            validate_audio_block(2, 3_199, 1_600, 2, 3_200, 48_000, 30),
            Err(MatroskaExportError::AudioSampleOffsetMismatch {
                frame_index: 2,
                expected: 3_200,
                found: 3_199,
            })
        );
    }

    #[test]
    fn audio_validation_rejects_running_total_drift() {
        // 44.1 kHz @ 24 fps = 1837.5 samples/frame.
        // Frame 0 with 1838 passes, but a second 1838-sample frame drifts to 3676 (expected 3675).
        assert!(validate_audio_block(0, 0, 1_838, 0, 0, 44_100, 24).is_ok());
        assert_eq!(
            validate_audio_block(1, 1_838, 1_838, 1, 1_838, 44_100, 24),
            Err(MatroskaExportError::AudioSampleCountMismatch {
                frame_index: 1,
                expected_min: 3_675,
                expected_max: 3_675,
                found: 3_676,
                sample_rate: 44_100,
                fps: 24,
            })
        );

        // Two consecutive 1837-sample frames under-shoot to 3674 (expected 3675).
        assert!(validate_audio_block(0, 0, 1_837, 0, 0, 44_100, 24).is_ok());
        assert_eq!(
            validate_audio_block(1, 1_837, 1_837, 1, 1_837, 44_100, 24),
            Err(MatroskaExportError::AudioSampleCountMismatch {
                frame_index: 1,
                expected_min: 3_675,
                expected_max: 3_675,
                found: 3_674,
                sample_rate: 44_100,
                fps: 24,
            })
        );

        // 48 kHz @ 29 fps = 1655.1724...; repeated ceil blocks (1656) drift on frame 1 (3312 > 3311).
        assert!(validate_audio_block(0, 0, 1_656, 0, 0, 48_000, 29).is_ok());
        assert_eq!(
            validate_audio_block(1, 1_656, 1_656, 1, 1_656, 48_000, 29),
            Err(MatroskaExportError::AudioSampleCountMismatch {
                frame_index: 1,
                expected_min: 3_310,
                expected_max: 3_311,
                found: 3_312,
                sample_rate: 48_000,
                fps: 29,
            })
        );
    }

    #[test]
    fn audio_validation_accepts_non_integer_rates_and_partial_ranges() {
        let audio_at = |frame: u64, rate: u32, fps: u32| -> u64 {
            ((u128::from(frame) * u128::from(rate)) / u128::from(fps)) as u64
        };

        for (rate, fps, starts, frame_count) in [
            (44_100u32, 24u32, &[0u64, 1, 7, 13][..], 240u64),
            (44_100, 30, &[0, 1, 5], 120),
            (48_000, 29, &[0, 1, 17], 300),
            (44_100, 29, &[0, 1, 11], 300),
        ] {
            for &start in starts {
                let origin = audio_at(start, rate, fps);
                let mut written = 0u64;
                for i in 0..frame_count {
                    let frame = start + i;
                    let first = audio_at(frame, rate, fps);
                    let next = audio_at(frame + 1, rate, fps);
                    let block_len = (next - first) as usize;
                    let audio_first_sample = first - origin;
                    validate_audio_block(i, audio_first_sample, block_len, i, written, rate, fps)
                        .unwrap_or_else(|e| {
                            panic!(
                                "rate={rate} fps={fps} start={start} frame={i} failed unexpectedly: {e}"
                            )
                        });
                    written += block_len as u64;
                }
            }
        }
    }
}
