//! Mixed audio + 4K streaming media delivery orchestration (roadmap 4.6 + 3.16).
//!
//! Combines multi-track audio mixdown ([`super::audio_mixdown`]) with bounded-memory
//! UHD (3840x2160) streaming render ([`super::render_4k`]) and the staged LGPL ffmpeg
//! H.264 movie sink ([`super::movie_sink`]) into a single cancellable delivery job.
//!
//! Delivery runs in four weighted phases:
//! 1. [`DeliveryPhase::AudioMixdown`]: validates the multi-track [`MixdownSpec`], audits
//!    clip-boundary A/V sync, streams block-by-block mixdown for peak/overs and BS.1770
//!    loudness (and an optional sidecar PCM16 WAV), checking the shared cancel token on
//!    every block.
//! 2. [`DeliveryPhase::VideoRender`]: streams 4K frames and frame-aligned mixed audio
//!    through [`Render4kJob`] into a staged [`MovieSink`], sharing the same cancel token.
//! 3. [`DeliveryPhase::MuxPublish`]: flushes the H.264 encoder and muxes audio into a
//!    hidden sibling file next to the destination.
//! 4. [`DeliveryPhase::VerifyManifest`]: computes a streaming SHA-256 hex digest of the
//!    staged movie, runs `ffprobe` with bounded stdout/stderr to verify video & audio
//!    stream presence and A/V duration equality (failing closed on divergence or missing
//!    streams), stages and fsyncs the JSON manifest (when requested), and atomically
//!    publishes the verified movie (and manifest / optional WAV) via `rename`.
//!
//! Any cancellation, encoder error, or verification failure removes every staging file
//! and leaves any pre-existing deliverable at the destination byte-for-byte untouched.

use super::audio_mixdown::{
    AvSyncReport, MixStats, MixdownSpec, VideoRate, aligned_sample_count, f32_to_pcm16,
    stream_mix_blocks, verify_av_sync, wav_data_len, wav_header_pcm16_stereo,
};
use super::movie_sink::{MovieAudioCodec, MovieSink, MovieSinkConfig, MovieSinkReport};
use super::render_4k::{
    Render4kConfig, Render4kError, Render4kJob, Render4kReport, UHD_4K,
};
use foundation::json::{
    JsonOptions, JsonValue, parse_json_with_options, to_json_canonical, to_json_pretty,
};
use foundation::sha256::Sha256Hasher;
use nle::{
    AudioMixer, FrameSource, NleTimeline, StreamingPreview, StreamingRenderPipeline,
    loudness_meter::{ChannelRole, LoudnessMeter},
};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{BufWriter, ErrorKind, Read, Write},
    ops::Range,
    path::{Component, Path, PathBuf},
    process::{ChildStderr, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};

/// Schema version of [`DeliveryManifest`] JSON documents.
pub const DELIVERY_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Default maximum allowed `|video_duration - audio_duration|` (50 ms).
///
/// Tight enough to reject >1 frame of drift at 24 fps while accommodating native
/// AAC 1024-sample frame priming/padding (~21–24 ms at 48/44.1 kHz).
pub const DEFAULT_AV_DURATION_TOLERANCE_SECS: f64 = 0.05;

/// Upper bound on `ffprobe` JSON stdout (256 KiB). Exceeding it fails closed.
pub const DEFAULT_FFPROBE_STDOUT_LIMIT_BYTES: usize = 256 * 1024;

/// Maximum `ffprobe` stderr diagnostic bytes retained in error messages.
pub const DEFAULT_FFPROBE_STDERR_LIMIT_BYTES: usize = 8 * 1024;

/// Suffix of temporary staging files created by [`DeliveryJob`].
pub const DELIVERY_STAGING_SUFFIX: &str = ".deliver.tmp";

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_AV_DURATION_TOLERANCE_SECS: f64 = 1.0;
const STAGING_ATTEMPTS: u64 = 64;
const STEREO_CHANNELS: [ChannelRole; 2] = [ChannelRole::Left, ChannelRole::Right];

static NEXT_DELIVER_STAGE: AtomicU64 = AtomicU64::new(0);

/// Execution phase of a mixed audio + 4K delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryPhase {
    /// Multi-track audio mixdown, A/V boundary audit, peak/overs and BS.1770 loudness.
    AudioMixdown,
    /// Bounded-memory 4K frame rendering + frame-aligned audio streaming into `MovieSink`.
    VideoRender,
    /// H.264 encoder flush and MP4/MOV muxing into the staged movie file.
    MuxPublish,
    /// Streaming SHA-256, `ffprobe` A/V verification, atomic publish and manifest write.
    VerifyManifest,
}

impl DeliveryPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AudioMixdown => "audio_mixdown",
            Self::VideoRender => "video_render",
            Self::MuxPublish => "mux_publish",
            Self::VerifyManifest => "verify_manifest",
        }
    }
}

impl fmt::Display for DeliveryPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Relative weights assigned to each [`DeliveryPhase`] for overall progress reporting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeliveryProgressWeights {
    pub audio_mixdown: f32,
    pub video_render: f32,
    pub mux_publish: f32,
    pub verify_manifest: f32,
}

impl Default for DeliveryProgressWeights {
    fn default() -> Self {
        Self {
            audio_mixdown: 0.10,
            video_render: 0.75,
            mux_publish: 0.10,
            verify_manifest: 0.05,
        }
    }
}

impl DeliveryProgressWeights {
    pub fn validate(&self) -> Result<(), DeliveryError> {
        let parts = [
            ("audio_mixdown", self.audio_mixdown),
            ("video_render", self.video_render),
            ("mux_publish", self.mux_publish),
            ("verify_manifest", self.verify_manifest),
        ];
        let mut total = 0.0_f64;
        for (name, w) in parts {
            if !w.is_finite() || w <= 0.0 {
                return Err(DeliveryError::Config(format!(
                    "progress weight '{name}' must be finite and > 0 (got {w})"
                )));
            }
            total += f64::from(w);
        }
        if !total.is_finite() || total <= 0.0 {
            return Err(DeliveryError::Config(
                "progress weights sum must be finite and > 0".into(),
            ));
        }
        Ok(())
    }

    /// Compute overall percentage in `[0.0, 100.0]` for `phase` and `phase_fraction` in `[0.0, 1.0]`.
    #[must_use]
    pub fn overall_percent(&self, phase: DeliveryPhase, phase_fraction: f32) -> f32 {
        let clamped = if phase_fraction.is_finite() {
            phase_fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if matches!(phase, DeliveryPhase::VerifyManifest) && clamped >= 1.0 {
            return 100.0;
        }
        let total = f64::from(self.audio_mixdown)
            + f64::from(self.video_render)
            + f64::from(self.mux_publish)
            + f64::from(self.verify_manifest);
        if !total.is_finite() || total <= 0.0 {
            return 0.0;
        }
        let (base, span) = match phase {
            DeliveryPhase::AudioMixdown => (0.0, f64::from(self.audio_mixdown)),
            DeliveryPhase::VideoRender => {
                (f64::from(self.audio_mixdown), f64::from(self.video_render))
            }
            DeliveryPhase::MuxPublish => (
                f64::from(self.audio_mixdown) + f64::from(self.video_render),
                f64::from(self.mux_publish),
            ),
            DeliveryPhase::VerifyManifest => (
                f64::from(self.audio_mixdown)
                    + f64::from(self.video_render)
                    + f64::from(self.mux_publish),
                f64::from(self.verify_manifest),
            ),
        };
        (((base + span * f64::from(clamped)) / total) * 100.0).clamp(0.0, 100.0) as f32
    }
}

/// Shared progress update emitted across all phases of [`DeliveryJob`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeliveryProgress {
    pub phase: DeliveryPhase,
    /// Progress within `phase` in `[0.0, 1.0]`.
    pub phase_fraction: f32,
    /// Weighted progress across all phases in `[0.0, 100.0]`.
    pub overall_percent: f32,
    /// Video frames delivered to the sink so far.
    pub frames_rendered: u64,
    /// Total video frames in this delivery.
    pub total_frames: u64,
    /// Audio stereo samples processed during mixdown so far.
    pub audio_samples_mixed: u64,
    /// Total expected audio stereo samples for this delivery.
    pub total_audio_samples: u64,
    /// Staged/published movie bytes from the sink byte meter.
    pub bytes_written: u64,
    /// Wall-clock milliseconds since delivery started.
    pub elapsed_ms: u64,
}

/// Why a mixed delivery did not publish a finished movie.
#[derive(Debug, Clone, PartialEq)]
pub enum DeliveryError {
    /// Shared cancel token was triggered. Staging files were removed and the
    /// destination path was left untouched.
    Cancelled {
        phase: DeliveryPhase,
        frames_rendered: u64,
    },
    /// Invalid config, unsafe output path, or mismatched audio/video timing.
    Config(String),
    /// Multi-track audio mixdown or A/V sync boundary audit failed.
    AudioMixdown(String),
    /// Staged LGPL `ffmpeg` or `ffprobe` is unavailable or invalid.
    ToolUnavailable(String),
    /// 4K streaming render or movie sink failed.
    Render(String),
    /// Encoder flush, muxing or staging publish failed.
    Mux(String),
    /// `ffprobe` execution, stream inspection, or A/V duration check failed (fail closed).
    Verification(String),
    /// Filesystem I/O failed while staging, hashing, renaming, or writing the manifest.
    Io(String),
}

impl fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled {
                phase,
                frames_rendered,
            } => write!(
                f,
                "media delivery cancelled during {phase} after {frames_rendered} frames"
            ),
            Self::Config(e) => write!(f, "media delivery config: {e}"),
            Self::AudioMixdown(e) => write!(f, "media delivery audio mixdown: {e}"),
            Self::ToolUnavailable(e) => write!(f, "media delivery tool unavailable: {e}"),
            Self::Render(e) => write!(f, "media delivery 4K render: {e}"),
            Self::Mux(e) => write!(f, "media delivery mux: {e}"),
            Self::Verification(e) => write!(f, "media delivery verification: {e}"),
            Self::Io(e) => write!(f, "media delivery I/O: {e}"),
        }
    }
}

impl std::error::Error for DeliveryError {}

/// Configuration for a mixed audio + 4K streaming video delivery.
#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryConfig {
    /// Destination path of the delivered movie (e.g. `reel_4k.mp4` or `reel_4k.mov`).
    pub output_path: PathBuf,
    /// Optional destination path for the JSON [`DeliveryManifest`].
    pub manifest_path: Option<PathBuf>,
    /// Optional destination path for a sidecar PCM16 stereo WAV of the mixed audio.
    pub sidecar_wav_path: Option<PathBuf>,
    /// Bounded-memory 4K render settings.
    pub render: Render4kConfig,
    /// Target H.264 bitrate in kbit/s.
    pub video_bitrate_kbps: u32,
    /// Output audio codec & container (`Aac` -> MP4, `Pcm16` -> MOV).
    pub audio_codec: MovieAudioCodec,
    /// Tight tolerance on `|video_duration - audio_duration|` and deviation from expected
    /// timeline duration reported by `ffprobe`.
    pub av_duration_tolerance_secs: f64,
    /// Relative phase weights for [`DeliveryProgress::overall_percent`].
    pub progress_weights: DeliveryProgressWeights,
    /// Optional explicit `ffmpeg` binary (defaults to `crate::resolve_studio_ffmpeg`).
    pub ffmpeg_path: Option<PathBuf>,
    /// Optional explicit `ffprobe` binary (defaults to sibling `ffprobe(.exe)` beside `ffmpeg`).
    pub ffprobe_path: Option<PathBuf>,
}

impl DeliveryConfig {
    /// UHD 3840x2160 H.264 (40 Mbit/s) + 256 kbit/s AAC MP4 delivery configuration.
    #[must_use]
    pub fn uhd_4k(output_path: impl Into<PathBuf>, fps: u32) -> Self {
        Self {
            output_path: output_path.into(),
            manifest_path: None,
            sidecar_wav_path: None,
            render: Render4kConfig::new(fps),
            video_bitrate_kbps: 40_000,
            audio_codec: MovieAudioCodec::Aac { bitrate_kbps: 256 },
            av_duration_tolerance_secs: DEFAULT_AV_DURATION_TOLERANCE_SECS,
            progress_weights: DeliveryProgressWeights::default(),
            ffmpeg_path: None,
            ffprobe_path: None,
        }
    }

    #[must_use]
    pub fn with_manifest_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.manifest_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_sidecar_wav_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.sidecar_wav_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_render(mut self, render: Render4kConfig) -> Self {
        self.render = render;
        self
    }

    #[must_use]
    pub fn with_cache_frames(mut self, frames: usize) -> Self {
        self.render = self.render.with_cache_frames(frames);
        self
    }

    #[must_use]
    pub fn with_progress_chunk(mut self, frames: u64) -> Self {
        self.render = self.render.with_progress_chunk(frames);
        self
    }

    #[must_use]
    pub fn with_range(mut self, range: Range<u64>) -> Self {
        self.render = self.render.with_range(range);
        self
    }

    #[must_use]
    pub const fn with_video_bitrate_kbps(mut self, kbps: u32) -> Self {
        self.video_bitrate_kbps = kbps;
        self
    }

    #[must_use]
    pub const fn with_audio_codec(mut self, codec: MovieAudioCodec) -> Self {
        self.audio_codec = codec;
        self
    }

    #[must_use]
    pub const fn with_av_duration_tolerance_secs(mut self, secs: f64) -> Self {
        self.av_duration_tolerance_secs = secs;
        self
    }

    #[must_use]
    pub const fn with_progress_weights(mut self, weights: DeliveryProgressWeights) -> Self {
        self.progress_weights = weights;
        self
    }

    #[must_use]
    pub fn with_ffmpeg_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.ffmpeg_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_ffprobe_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.ffprobe_path = Some(path.into());
        self
    }

    /// Build the [`MovieSinkConfig`] corresponding to this delivery configuration.
    #[must_use]
    pub const fn movie_sink_config(&self, sample_rate: u32) -> MovieSinkConfig {
        MovieSinkConfig::uhd_4k(self.render.fps, Some(sample_rate))
            .with_audio_codec(self.audio_codec)
            .with_video_bitrate_kbps(self.video_bitrate_kbps)
    }

    /// Validate render settings, weights, tolerance, and all destination paths.
    pub fn validate(&self) -> Result<(), DeliveryError> {
        self.render
            .validate()
            .map_err(|e| DeliveryError::Config(e.to_string()))?;
        self.progress_weights.validate()?;
        if !self.av_duration_tolerance_secs.is_finite()
            || !(0.0..=MAX_AV_DURATION_TOLERANCE_SECS).contains(&self.av_duration_tolerance_secs)
        {
            return Err(DeliveryError::Config(format!(
                "av_duration_tolerance_secs {} outside 0.0..={MAX_AV_DURATION_TOLERANCE_SECS}",
                self.av_duration_tolerance_secs
            )));
        }
        // Validate video bitrate & codec constraints early (using a nominal rate).
        self.movie_sink_config(48_000)
            .validate()
            .map_err(DeliveryError::Config)?;

        let out = validate_output_path(&self.output_path)?;
        let manifest = self
            .manifest_path
            .as_deref()
            .map(validate_output_path)
            .transpose()?;
        let wav = self
            .sidecar_wav_path
            .as_deref()
            .map(validate_output_path)
            .transpose()?;

        if let Some(m) = &manifest
            && m == &out
        {
            return Err(DeliveryError::Config(
                "manifest_path must differ from output_path".into(),
            ));
        }
        if let Some(w) = &wav {
            if w == &out {
                return Err(DeliveryError::Config(
                    "sidecar_wav_path must differ from output_path".into(),
                ));
            }
            if manifest.as_ref() == Some(w) {
                return Err(DeliveryError::Config(
                    "sidecar_wav_path must differ from manifest_path".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Probed video stream metadata extracted from `ffprobe`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbedVideoStream {
    pub codec_name: String,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: Option<String>,
    pub frame_count: Option<u64>,
    pub duration_secs: f64,
}

/// Probed audio stream metadata extracted from `ffprobe`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbedAudioStream {
    pub codec_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: f64,
}

/// Parsed `ffprobe` inspection summary for a delivered movie.
#[derive(Debug, Clone, PartialEq)]
pub struct FfprobeMediaInfo {
    pub format_name: Option<String>,
    pub container_duration_secs: Option<f64>,
    pub video: Option<ProbedVideoStream>,
    pub audio: Option<ProbedAudioStream>,
}

/// Result of checking video/audio stream presence and duration equality.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvDurationCheck {
    pub expected_duration_secs: f64,
    pub video_duration_secs: f64,
    pub audio_duration_secs: f64,
    pub duration_diff_secs: f64,
    pub tolerance_secs: f64,
    pub passed: bool,
}

/// Serializable delivery manifest / report written as deterministic JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryManifest {
    pub schema_version: u32,
    pub output_path: String,
    pub container: String,
    pub file_bytes: u64,
    pub sha256_hex: String,
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frame_count: u64,
    pub audio_codec: String,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub audio_sample_count: u64,
    pub audio_peak_amplitude: f32,
    pub audio_overs: u64,
    pub audio_integrated_lufs: Option<f64>,
    pub video_duration_secs: f64,
    pub audio_duration_secs: f64,
    pub av_duration_diff_secs: f64,
    pub av_duration_tolerance_secs: f64,
    pub av_duration_equal: bool,
    pub av_sync_locked: bool,
    pub sidecar_wav_path: Option<String>,
    pub sidecar_wav_sha256_hex: Option<String>,
}

impl DeliveryManifest {
    /// Convert this manifest into a deterministic [`JsonValue`] tree.
    pub fn to_json_value(&self) -> Result<JsonValue, DeliveryError> {
        let mut map = BTreeMap::new();
        map.insert(
            "schema_version".into(),
            JsonValue::Int(i64::from(self.schema_version)),
        );
        map.insert(
            "output_path".into(),
            JsonValue::String(self.output_path.clone()),
        );
        map.insert(
            "container".into(),
            JsonValue::String(self.container.clone()),
        );
        map.insert("file_bytes".into(), json_u64(self.file_bytes, "file_bytes")?);
        map.insert(
            "sha256_hex".into(),
            JsonValue::String(self.sha256_hex.clone()),
        );
        map.insert(
            "video_codec".into(),
            JsonValue::String(self.video_codec.clone()),
        );
        map.insert("width".into(), JsonValue::Int(i64::from(self.width)));
        map.insert("height".into(), JsonValue::Int(i64::from(self.height)));
        map.insert("fps".into(), JsonValue::Int(i64::from(self.fps)));
        map.insert(
            "frame_count".into(),
            json_u64(self.frame_count, "frame_count")?,
        );
        map.insert(
            "audio_codec".into(),
            JsonValue::String(self.audio_codec.clone()),
        );
        map.insert(
            "audio_sample_rate".into(),
            JsonValue::Int(i64::from(self.audio_sample_rate)),
        );
        map.insert(
            "audio_channels".into(),
            JsonValue::Int(i64::from(self.audio_channels)),
        );
        map.insert(
            "audio_sample_count".into(),
            json_u64(self.audio_sample_count, "audio_sample_count")?,
        );
        map.insert(
            "audio_peak_amplitude".into(),
            json_f64(f64::from(self.audio_peak_amplitude), "audio_peak_amplitude")?,
        );
        map.insert(
            "audio_overs".into(),
            json_u64(self.audio_overs, "audio_overs")?,
        );
        map.insert(
            "audio_integrated_lufs".into(),
            match self.audio_integrated_lufs {
                Some(lufs) => json_f64(lufs, "audio_integrated_lufs")?,
                None => JsonValue::Null,
            },
        );
        map.insert(
            "video_duration_secs".into(),
            json_f64(self.video_duration_secs, "video_duration_secs")?,
        );
        map.insert(
            "audio_duration_secs".into(),
            json_f64(self.audio_duration_secs, "audio_duration_secs")?,
        );
        map.insert(
            "av_duration_diff_secs".into(),
            json_f64(self.av_duration_diff_secs, "av_duration_diff_secs")?,
        );
        map.insert(
            "av_duration_tolerance_secs".into(),
            json_f64(
                self.av_duration_tolerance_secs,
                "av_duration_tolerance_secs",
            )?,
        );
        map.insert(
            "av_duration_equal".into(),
            JsonValue::Bool(self.av_duration_equal),
        );
        map.insert("av_sync_locked".into(), JsonValue::Bool(self.av_sync_locked));
        map.insert(
            "sidecar_wav_path".into(),
            self.sidecar_wav_path
                .clone()
                .map_or(JsonValue::Null, JsonValue::String),
        );
        map.insert(
            "sidecar_wav_sha256_hex".into(),
            self.sidecar_wav_sha256_hex
                .clone()
                .map_or(JsonValue::Null, JsonValue::String),
        );
        Ok(JsonValue::Object(map))
    }

    /// Serialize to deterministic 2-space pretty JSON with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, DeliveryError> {
        let val = self.to_json_value()?;
        let mut s =
            to_json_pretty(&val).map_err(|e| DeliveryError::Io(format!("serialize manifest: {e}")))?;
        s.push('\n');
        Ok(s)
    }

    /// Serialize to compact deterministic canonical JSON.
    pub fn to_json_canonical(&self) -> Result<String, DeliveryError> {
        let val = self.to_json_value()?;
        to_json_canonical(&val)
            .map_err(|e| DeliveryError::Io(format!("serialize canonical manifest: {e}")))
    }

    /// Parse and validate a [`DeliveryManifest`] from JSON text.
    pub fn from_json_str(input: &str) -> Result<Self, DeliveryError> {
        let val = parse_json_with_options(input, JsonOptions::strict(MAX_MANIFEST_BYTES, 16))
            .map_err(|e| DeliveryError::Verification(format!("parse delivery manifest: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| DeliveryError::Verification("manifest must be a JSON object".into()))?;
        const KNOWN_FIELDS: &[&str] = &[
            "schema_version",
            "output_path",
            "container",
            "file_bytes",
            "sha256_hex",
            "video_codec",
            "width",
            "height",
            "fps",
            "frame_count",
            "audio_codec",
            "audio_sample_rate",
            "audio_channels",
            "audio_sample_count",
            "audio_peak_amplitude",
            "audio_overs",
            "audio_integrated_lufs",
            "video_duration_secs",
            "audio_duration_secs",
            "av_duration_diff_secs",
            "av_duration_tolerance_secs",
            "av_duration_equal",
            "av_sync_locked",
            "sidecar_wav_path",
            "sidecar_wav_sha256_hex",
        ];
        for key in obj.keys() {
            if !KNOWN_FIELDS.contains(&key.as_str()) {
                return Err(DeliveryError::Verification(format!(
                    "unknown delivery manifest field '{key}'"
                )));
            }
        }
        let schema_version = req_u32(obj, "schema_version")?;
        if schema_version != DELIVERY_MANIFEST_SCHEMA_VERSION {
            return Err(DeliveryError::Verification(format!(
                "unsupported manifest schema_version {schema_version} (expected {DELIVERY_MANIFEST_SCHEMA_VERSION})"
            )));
        }
        let sha256_hex = req_str(obj, "sha256_hex")?.to_string();
        if sha256_hex.len() != 64
            || !sha256_hex
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(DeliveryError::Verification(
                "manifest sha256_hex must be 64 lowercase hex characters".into(),
            ));
        }
        let sidecar_wav_sha256_hex = opt_str(obj, "sidecar_wav_sha256_hex")?;
        if let Some(ref h) = sidecar_wav_sha256_hex
            && (h.len() != 64 || !h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        {
            return Err(DeliveryError::Verification(
                "manifest sidecar_wav_sha256_hex must be 64 lowercase hex characters".into(),
            ));
        }
        let peak_f64 = req_f64(obj, "audio_peak_amplitude")?;
        let peak_f32 = peak_f64 as f32;
        if !peak_f32.is_finite() || peak_f32 < 0.0 {
            return Err(DeliveryError::Verification(
                "manifest audio_peak_amplitude must be finite and >= 0".into(),
            ));
        }
        let video_duration_secs = req_f64(obj, "video_duration_secs")?;
        let audio_duration_secs = req_f64(obj, "audio_duration_secs")?;
        let av_duration_diff_secs = req_f64(obj, "av_duration_diff_secs")?;
        let av_duration_tolerance_secs = req_f64(obj, "av_duration_tolerance_secs")?;
        if video_duration_secs <= 0.0
            || audio_duration_secs <= 0.0
            || av_duration_diff_secs < 0.0
            || av_duration_tolerance_secs < 0.0
        {
            return Err(DeliveryError::Verification(
                "manifest durations and tolerances must be valid non-negative numbers".into(),
            ));
        }
        Ok(Self {
            schema_version,
            output_path: req_str(obj, "output_path")?.to_string(),
            container: req_str(obj, "container")?.to_string(),
            file_bytes: req_u64(obj, "file_bytes")?,
            sha256_hex,
            video_codec: req_str(obj, "video_codec")?.to_string(),
            width: req_u32(obj, "width")?,
            height: req_u32(obj, "height")?,
            fps: req_u32(obj, "fps")?,
            frame_count: req_u64(obj, "frame_count")?,
            audio_codec: req_str(obj, "audio_codec")?.to_string(),
            audio_sample_rate: req_u32(obj, "audio_sample_rate")?,
            audio_channels: u16::try_from(req_u32(obj, "audio_channels")?)
                .map_err(|_| DeliveryError::Verification("audio_channels overflow".into()))?,
            audio_sample_count: req_u64(obj, "audio_sample_count")?,
            audio_peak_amplitude: peak_f32,
            audio_overs: req_u64(obj, "audio_overs")?,
            audio_integrated_lufs: opt_f64(obj, "audio_integrated_lufs")?,
            video_duration_secs,
            audio_duration_secs,
            av_duration_diff_secs,
            av_duration_tolerance_secs,
            av_duration_equal: req_bool(obj, "av_duration_equal")?,
            av_sync_locked: req_bool(obj, "av_sync_locked")?,
            sidecar_wav_path: opt_str(obj, "sidecar_wav_path")?,
            sidecar_wav_sha256_hex,
        })
    }
}

/// Complete outcome of a verified mixed audio + 4K streaming delivery.
#[derive(Debug, Clone)]
pub struct DeliveryReport {
    pub output_path: PathBuf,
    pub manifest_path: Option<PathBuf>,
    pub sidecar_wav_path: Option<PathBuf>,
    pub manifest: DeliveryManifest,
    pub movie: MovieSinkReport,
    pub render: Render4kReport,
    pub audio_stats: MixStats,
    pub av_sync: AvSyncReport,
    pub probe: FfprobeMediaInfo,
    pub av_duration_check: AvDurationCheck,
    pub progress_reports: u64,
}

/// Orchestrates multi-track audio mixdown + 4K streaming render + H.264 movie sink
/// + SHA-256 digest + `ffprobe` A/V verification + atomic manifest publish.
#[derive(Debug, Clone)]
pub struct DeliveryJob {
    config: DeliveryConfig,
    cancel: Arc<AtomicBool>,
    sources: crate::media_import::ExportSources,
}

impl DeliveryJob {
    pub fn new(config: DeliveryConfig) -> Result<Self, DeliveryError> {
        config.validate()?;
        Ok(Self {
            config,
            cancel: Arc::new(AtomicBool::new(false)),
            sources: Default::default(),
        })
    }

    pub(crate) fn with_export_sources(
        mut self,
        sources: crate::media_import::ExportSources,
    ) -> Self {
        self.sources = sources;
        self
    }

    fn check_sources(&self) -> Result<(), DeliveryError> {
        let config = &self.config;
        let paths = std::iter::once(config.output_path.as_path())
            .chain(config.manifest_path.as_deref())
            .chain(config.sidecar_wav_path.as_deref());
        self.sources
            .check_outputs(paths)
            .map_err(DeliveryError::Config)
    }

    /// Share an external cancel token across audio mixdown, 4K render, mux, and verify.
    #[must_use]
    pub fn with_cancel_token(mut self, token: Arc<AtomicBool>) -> Self {
        self.cancel = token;
        self
    }

    /// Cancel token checked across every delivery phase. Store `true` to cancel.
    #[must_use]
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn config(&self) -> &DeliveryConfig {
        &self.config
    }

    /// Deliver a finished mixed-audio 4K movie from `edit`, `source`, and `mixdown`.
    pub fn deliver<S: FrameSource>(
        &self,
        edit: &NleTimeline,
        source: S,
        mixdown: &MixdownSpec,
        progress: &mut dyn FnMut(&DeliveryProgress),
    ) -> Result<DeliveryReport, DeliveryError> {
        let render_job = Render4kJob::new(self.config.render.clone())
            .map_err(|e| DeliveryError::Config(e.to_string()))?;
        let mut preview = render_job
            .preview(source)
            .map_err(|e| DeliveryError::Config(e.to_string()))?;
        self.deliver_with_preview(edit, &mut preview, mixdown, progress)
    }

    /// Deliver a finished mixed-audio 4K movie using a caller-owned [`StreamingPreview`].
    ///
    /// Useful when callers or tests want to inspect cache hits/evictions or source
    /// decode counts after delivery completes.
    pub fn deliver_with_preview<S: FrameSource>(
        &self,
        edit: &NleTimeline,
        preview: &mut StreamingPreview<S>,
        mixdown: &MixdownSpec,
        progress: &mut dyn FnMut(&DeliveryProgress),
    ) -> Result<DeliveryReport, DeliveryError> {
        let started = Instant::now();
        self.config.validate()?;
        self.check_sources()?;

        // Resolve and validate all output paths up front before doing any work.
        let output_abs = validate_output_path(&self.config.output_path)?;
        let manifest_abs = self
            .config
            .manifest_path
            .as_deref()
            .map(validate_output_path)
            .transpose()?;
        let sidecar_wav_abs = self
            .config
            .sidecar_wav_path
            .as_deref()
            .map(validate_output_path)
            .transpose()?;

        // Check cancellation before resolving external tools or touching the filesystem.
        if self.is_cancelled() {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::AudioMixdown,
                frames_rendered: 0,
            });
        }

        // Resolve staged LGPL ffmpeg + ffprobe up front (fail closed if either is missing).
        let (ffmpeg, ffprobe) = self.resolve_tools()?;

        // Validate timeline / range / mixdown clock compatibility.
        let edit_frames = StreamingRenderPipeline::edit_frames(edit)
            .map_err(|e| DeliveryError::Config(format!("timeline frames: {e}")))?;
        let range = self.config.render.range.clone().unwrap_or(0..edit_frames);
        if range.is_empty() || range.end > edit_frames {
            return Err(DeliveryError::Config(format!(
                "render range {range:?} invalid for {edit_frames}-frame edit"
            )));
        }
        let delivered_frames = range.end - range.start;
        validate_mixdown_alignment(mixdown, self.config.render.fps, edit_frames, &range)?;

        let sink_config = self.config.movie_sink_config(mixdown.sample_rate);
        sink_config.validate().map_err(DeliveryError::Config)?;

        let start_sample =
            aligned_sample_count(range.start, mixdown.sample_rate, mixdown.fps)
                .map_err(DeliveryError::AudioMixdown)?;
        let end_sample = aligned_sample_count(range.end, mixdown.sample_rate, mixdown.fps)
            .map_err(DeliveryError::AudioMixdown)?;
        let total_audio_samples = end_sample.saturating_sub(start_sample);

        let mut progress_reports = 0u64;
        let weights = self.config.progress_weights;
        let elapsed_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        // Phase 1: Audio mixdown, A/V boundary audit, loudness metering (+ optional staged WAV).
        let mut staged_wav = match &sidecar_wav_abs {
            Some(wav_dest) => Some(reserve_staging(wav_dest, "wav")?),
            None => None,
        };
        let (mixer, audio_stats, av_sync, sidecar_wav_sha256) = self.run_audio_mixdown_phase(
            mixdown,
            &range,
            start_sample,
            end_sample,
            staged_wav.as_ref().map(|g| g.path.as_path()),
            |samples_mixed, phase_frac| {
                progress_reports += 1;
                progress(&DeliveryProgress {
                    phase: DeliveryPhase::AudioMixdown,
                    phase_fraction: phase_frac,
                    overall_percent: weights
                        .overall_percent(DeliveryPhase::AudioMixdown, phase_frac),
                    frames_rendered: 0,
                    total_frames: delivered_frames,
                    audio_samples_mixed: samples_mixed,
                    total_audio_samples,
                    bytes_written: 0,
                    elapsed_ms: elapsed_ms(),
                });
            },
        )?;

        if self.is_cancelled() {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::AudioMixdown,
                frames_rendered: 0,
            });
        }

        // Reserve a sibling staged movie path so `MovieSink::finish` never overwrites
        // `output_abs` before SHA-256 and `ffprobe` verification pass.
        let mut staged_movie = reserve_staging(&output_abs, "movie")?;
        let mut sink = MovieSink::create_with_ffmpeg(&ffmpeg, &staged_movie.path, sink_config)
            .map_err(|e| DeliveryError::Render(e.to_string()))?;
        let byte_meter = sink.byte_meter();

        let render_job = Render4kJob::new(self.config.render.clone())
            .map_err(|e| DeliveryError::Config(e.to_string()))?
            .with_cancel_token(self.cancel.clone())
            .with_byte_meter(byte_meter.clone());

        // Phase 2: 4K streaming render into MovieSink.
        let mut render_report = render_job
            .render_into(edit, preview, Some(&mixer), &mut sink, &mut |rp| {
                let frac = if rp.total_frames == 0 || rp.frame == rp.total_frames {
                    1.0
                } else {
                    (rp.frame as f64 / rp.total_frames as f64) as f32
                };
                progress_reports += 1;
                progress(&DeliveryProgress {
                    phase: DeliveryPhase::VideoRender,
                    phase_fraction: frac,
                    overall_percent: weights.overall_percent(DeliveryPhase::VideoRender, frac),
                    frames_rendered: rp.frame,
                    total_frames: rp.total_frames,
                    audio_samples_mixed: total_audio_samples,
                    total_audio_samples,
                    bytes_written: rp.bytes_written,
                    elapsed_ms: elapsed_ms(),
                });
            })
            .map_err(|err| match err {
                Render4kError::Cancelled { frames_rendered } => DeliveryError::Cancelled {
                    phase: DeliveryPhase::VideoRender,
                    frames_rendered,
                },
                Render4kError::Config(e) => DeliveryError::Config(e),
                Render4kError::Render(e) => DeliveryError::Render(e),
                Render4kError::Finish(e) => DeliveryError::Mux(e),
            })?;

        // Phase 3: Flush H.264 encoder and mux audio into the staged movie.
        if self.is_cancelled() {
            sink.abort();
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::MuxPublish,
                frames_rendered: delivered_frames,
            });
        }
        progress_reports += 1;
        progress(&DeliveryProgress {
            phase: DeliveryPhase::MuxPublish,
            phase_fraction: 0.0,
            overall_percent: weights.overall_percent(DeliveryPhase::MuxPublish, 0.0),
            frames_rendered: delivered_frames,
            total_frames: delivered_frames,
            audio_samples_mixed: total_audio_samples,
            total_audio_samples,
            bytes_written: byte_meter.load(Ordering::Relaxed),
            elapsed_ms: elapsed_ms(),
        });

        let mut movie_report = sink
            .finish()
            .map_err(|e| DeliveryError::Mux(e.to_string()))?;
        render_report.bytes_written = byte_meter.load(Ordering::Relaxed);

        progress_reports += 1;
        progress(&DeliveryProgress {
            phase: DeliveryPhase::MuxPublish,
            phase_fraction: 1.0,
            overall_percent: weights.overall_percent(DeliveryPhase::MuxPublish, 1.0),
            frames_rendered: delivered_frames,
            total_frames: delivered_frames,
            audio_samples_mixed: total_audio_samples,
            total_audio_samples,
            bytes_written: movie_report.bytes,
            elapsed_ms: elapsed_ms(),
        });

        // Phase 4: Verify (streaming SHA-256 + ffprobe A/V duration equality) & atomic publish.
        if self.is_cancelled() {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::VerifyManifest,
                frames_rendered: delivered_frames,
            });
        }
        progress_reports += 1;
        progress(&DeliveryProgress {
            phase: DeliveryPhase::VerifyManifest,
            phase_fraction: 0.0,
            overall_percent: weights.overall_percent(DeliveryPhase::VerifyManifest, 0.0),
            frames_rendered: delivered_frames,
            total_frames: delivered_frames,
            audio_samples_mixed: total_audio_samples,
            total_audio_samples,
            bytes_written: movie_report.bytes,
            elapsed_ms: elapsed_ms(),
        });

        let (hashed_bytes, sha256_hex) =
            sha256_file_cancellable(&staged_movie.path, &self.cancel, delivered_frames)?;
        if hashed_bytes != movie_report.bytes {
            return Err(DeliveryError::Verification(format!(
                "staged movie size changed during hashing ({hashed_bytes} vs {} bytes)",
                movie_report.bytes
            )));
        }

        if self.is_cancelled() {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::VerifyManifest,
                frames_rendered: delivered_frames,
            });
        }

        let probe = probe_movie(&ffprobe, &staged_movie.path)?;
        let av_duration_check = verify_probe_av_sync(
            &probe,
            UHD_4K.0,
            UHD_4K.1,
            delivered_frames,
            self.config.render.fps,
            mixdown.sample_rate,
            self.config.av_duration_tolerance_secs,
        )?;

        let probed_video = probe
            .video
            .as_ref()
            .ok_or_else(|| DeliveryError::Verification("missing probed video stream".into()))?;
        let probed_audio = probe
            .audio
            .as_ref()
            .ok_or_else(|| DeliveryError::Verification("missing probed audio stream".into()))?;

        let manifest = DeliveryManifest {
            schema_version: DELIVERY_MANIFEST_SCHEMA_VERSION,
            output_path: output_abs.to_string_lossy().into_owned(),
            container: movie_report.container.to_string(),
            file_bytes: movie_report.bytes,
            sha256_hex,
            video_codec: probed_video.codec_name.clone(),
            width: probed_video.width,
            height: probed_video.height,
            fps: self.config.render.fps,
            frame_count: movie_report.frames,
            audio_codec: probed_audio.codec_name.clone(),
            audio_sample_rate: probed_audio.sample_rate,
            audio_channels: probed_audio.channels,
            audio_sample_count: movie_report.audio_samples,
            audio_peak_amplitude: audio_stats.peak_amplitude,
            audio_overs: audio_stats.overs,
            audio_integrated_lufs: audio_stats.integrated_lufs,
            video_duration_secs: av_duration_check.video_duration_secs,
            audio_duration_secs: av_duration_check.audio_duration_secs,
            av_duration_diff_secs: av_duration_check.duration_diff_secs,
            av_duration_tolerance_secs: av_duration_check.tolerance_secs,
            av_duration_equal: av_duration_check.passed,
            av_sync_locked: av_sync.is_locked(),
            sidecar_wav_path: sidecar_wav_abs
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            sidecar_wav_sha256_hex: sidecar_wav_sha256,
        };

        // Stage and fsync the manifest JSON before touching `output_abs` so a serialization
        // or write failure cannot leave an unmanifested movie published.
        let mut staged_manifest = match &manifest_abs {
            Some(dest) => {
                let json = manifest.to_json_pretty()?;
                Some(stage_bytes_synced(dest, "manifest", json.as_bytes())?)
            }
            None => None,
        };

        // Source links may have moved during rendering or manifest staging.
        self.check_sources()?;

        // Final cancel check immediately before atomic rename.
        if self.is_cancelled() {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::VerifyManifest,
                frames_rendered: delivered_frames,
            });
        }

        // Re-verify targets are not symlinks/dirs before atomic publish.
        let _ = validate_output_path(&output_abs)?;
        if let Some(m) = &manifest_abs {
            let _ = validate_output_path(m)?;
        }
        if let Some(w) = &sidecar_wav_abs {
            let _ = validate_output_path(w)?;
        }

        // Atomic publish of movie, then manifest and optional sidecar WAV.
        fs::rename(&staged_movie.path, &output_abs).map_err(|e| {
            DeliveryError::Io(format!(
                "publish verified movie {}: {e}",
                output_abs.display()
            ))
        })?;
        staged_movie.disarm();
        movie_report.path = output_abs.clone();

        if let (Some(mut staged_m), Some(dest_m)) = (staged_manifest.take(), &manifest_abs) {
            fs::rename(&staged_m.path, dest_m).map_err(|e| {
                DeliveryError::Io(format!("publish manifest {}: {e}", dest_m.display()))
            })?;
            staged_m.disarm();
        }
        if let (Some(mut staged_w), Some(dest_w)) = (staged_wav.take(), &sidecar_wav_abs) {
            fs::rename(&staged_w.path, dest_w).map_err(|e| {
                DeliveryError::Io(format!("publish sidecar WAV {}: {e}", dest_w.display()))
            })?;
            staged_w.disarm();
        }

        progress_reports += 1;
        progress(&DeliveryProgress {
            phase: DeliveryPhase::VerifyManifest,
            phase_fraction: 1.0,
            overall_percent: weights.overall_percent(DeliveryPhase::VerifyManifest, 1.0),
            frames_rendered: delivered_frames,
            total_frames: delivered_frames,
            audio_samples_mixed: total_audio_samples,
            total_audio_samples,
            bytes_written: movie_report.bytes,
            elapsed_ms: elapsed_ms(),
        });

        Ok(DeliveryReport {
            output_path: output_abs,
            manifest_path: manifest_abs,
            sidecar_wav_path: sidecar_wav_abs,
            manifest,
            movie: movie_report,
            render: render_report,
            audio_stats,
            av_sync,
            probe,
            av_duration_check,
            progress_reports,
        })
    }

    fn resolve_tools(&self) -> Result<(PathBuf, PathBuf), DeliveryError> {
        let ffmpeg = match &self.config.ffmpeg_path {
            Some(p) => {
                if !p.is_file() {
                    return Err(DeliveryError::ToolUnavailable(format!(
                        "explicit ffmpeg {} is not a file",
                        p.display()
                    )));
                }
                p.clone()
            }
            None => crate::resolve_studio_ffmpeg().map_err(DeliveryError::ToolUnavailable)?,
        };
        let ffprobe = match &self.config.ffprobe_path {
            Some(p) => {
                if !p.is_file() {
                    return Err(DeliveryError::ToolUnavailable(format!(
                        "explicit ffprobe {} is not a file",
                        p.display()
                    )));
                }
                p.clone()
            }
            None => resolve_ffprobe_for_ffmpeg(&ffmpeg)?,
        };
        Ok((ffmpeg, ffprobe))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_audio_mixdown_phase(
        &self,
        mixdown: &MixdownSpec,
        range: &Range<u64>,
        start_sample: u64,
        end_sample: u64,
        staged_wav_path: Option<&Path>,
        mut on_progress: impl FnMut(u64, f32),
    ) -> Result<(AudioMixer, MixStats, AvSyncReport, Option<String>), DeliveryError> {
        let mixer = mixdown
            .build_mixer()
            .map_err(DeliveryError::AudioMixdown)?;
        let av_sync = verify_av_sync(mixdown, &mixer).map_err(DeliveryError::AudioMixdown)?;
        if !av_sync.is_locked() {
            return Err(DeliveryError::AudioMixdown(format!(
                "audio mixdown A/V sync drift detected (max {} samples)",
                av_sync.max_abs_drift_samples
            )));
        }

        let total_samples = end_sample.saturating_sub(start_sample);
        let mut wav_writer = match staged_wav_path {
            Some(path) => {
                let data_bytes = wav_data_len(total_samples).ok_or_else(|| {
                    DeliveryError::AudioMixdown(
                        "sidecar WAV exceeds 4 GiB RIFF/WAVE limit".into(),
                    )
                })?;
                let file = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map_err(|e| {
                        DeliveryError::Io(format!("open staged WAV {}: {e}", path.display()))
                    })?;
                let mut w = BufWriter::with_capacity(64 * 1024, file);
                let header = wav_header_pcm16_stereo(mixdown.sample_rate, data_bytes);
                w.write_all(&header)
                    .map_err(|e| DeliveryError::Io(format!("write staged WAV header: {e}")))?;
                let mut hasher = Sha256Hasher::new();
                hasher.update(&header);
                Some((w, hasher, Vec::<u8>::new()))
            }
            None => None,
        };

        let full_edit = range.start == 0 && range.end == mixdown.total_frames;
        let stats = if full_edit {
            let mut mixed = 0u64;
            let cancel = &self.cancel;
            let (stats, _) = stream_mix_blocks(mixdown, |block| {
                if cancel.load(Ordering::Acquire) {
                    return Err(MIX_CANCELLED_SENTINEL.into());
                }
                if let Some((writer, hasher, pcm_bytes)) = wav_writer.as_mut() {
                    pcm_bytes.clear();
                    pcm_bytes.reserve(block.samples.len() * 4);
                    for &[l, r] in block.samples {
                        pcm_bytes.extend_from_slice(&f32_to_pcm16(l).to_le_bytes());
                        pcm_bytes.extend_from_slice(&f32_to_pcm16(r).to_le_bytes());
                    }
                    writer
                        .write_all(pcm_bytes)
                        .map_err(|e| format!("write staged WAV payload: {e}"))?;
                    hasher.update(pcm_bytes);
                }
                mixed += block.samples.len() as u64;
                let frac = if total_samples == 0 {
                    1.0
                } else {
                    (mixed as f64 / total_samples as f64).min(1.0) as f32
                };
                on_progress(mixed, frac);
                Ok(())
            })
            .map_err(|e| {
                if e == MIX_CANCELLED_SENTINEL || self.is_cancelled() {
                    DeliveryError::Cancelled {
                        phase: DeliveryPhase::AudioMixdown,
                        frames_rendered: 0,
                    }
                } else {
                    DeliveryError::AudioMixdown(e)
                }
            })?;
            if total_samples == 0 {
                on_progress(0, 1.0);
            }
            stats
        } else {
            // Subrange render: stream blocks across `[start_sample, end_sample)` with identical
            // peak/overs/BS.1770 metering and cancellation checks.
            let block_cap = mixdown.block_frames.min(total_samples.max(1) as usize);
            let mut block = vec![[0.0f32; 2]; block_cap];
            let mut meter = if mixdown.measure_loudness {
                Some(
                    LoudnessMeter::new(mixdown.sample_rate, &STEREO_CHANNELS)
                        .map_err(|e| DeliveryError::AudioMixdown(e.to_string()))?,
                )
            } else {
                None
            };
            let mut interleaved = if meter.is_some() {
                Vec::with_capacity(block_cap * 2)
            } else {
                Vec::new()
            };
            let mut stats = MixStats::default();
            let mut cursor = start_sample;
            let mut mixed = 0u64;
            while cursor < end_sample {
                if self.is_cancelled() {
                    return Err(DeliveryError::Cancelled {
                        phase: DeliveryPhase::AudioMixdown,
                        frames_rendered: 0,
                    });
                }
                let n = (end_sample - cursor).min(mixdown.block_frames as u64) as usize;
                let slice = &mut block[..n];
                let block_stats = mixer.mix_into(cursor, slice);
                if block_stats.non_finite > 0 {
                    return Err(DeliveryError::AudioMixdown(
                        "audio mix produced non-finite samples".into(),
                    ));
                }
                if let Some(m) = &mut meter {
                    interleaved.clear();
                    for &[l, r] in slice.iter() {
                        interleaved.push(l);
                        interleaved.push(r);
                    }
                    m.push_interleaved(&interleaved)
                        .map_err(|e| DeliveryError::AudioMixdown(e.to_string()))?;
                }
                if let Some((writer, hasher, pcm_bytes)) = wav_writer.as_mut() {
                    pcm_bytes.clear();
                    pcm_bytes.reserve(slice.len() * 4);
                    for &[l, r] in slice.iter() {
                        pcm_bytes.extend_from_slice(&f32_to_pcm16(l).to_le_bytes());
                        pcm_bytes.extend_from_slice(&f32_to_pcm16(r).to_le_bytes());
                    }
                    writer
                        .write_all(pcm_bytes)
                        .map_err(|e| DeliveryError::Io(format!("write staged WAV payload: {e}")))?;
                    hasher.update(pcm_bytes);
                }
                stats.sample_count += block_stats.frames;
                stats.peak_amplitude = stats.peak_amplitude.max(block_stats.peak);
                stats.overs += block_stats.clipped;
                stats.non_finite += block_stats.non_finite;
                stats.blocks += 1;
                cursor += n as u64;
                mixed += n as u64;
                let frac = if total_samples == 0 {
                    1.0
                } else {
                    (mixed as f64 / total_samples as f64).min(1.0) as f32
                };
                on_progress(mixed, frac);
            }
            if let Some(m) = meter {
                let report = m.report();
                stats.integrated_lufs = report.integrated_lufs;
                stats.loudness = Some(report);
            }
            if total_samples == 0 {
                on_progress(0, 1.0);
            }
            stats
        };

        let wav_sha = match wav_writer {
            Some((writer, hasher, _)) => {
                let file = writer
                    .into_inner()
                    .map_err(|e| DeliveryError::Io(format!("flush staged WAV: {}", e.error())))?;
                file.sync_all()
                    .map_err(|e| DeliveryError::Io(format!("sync staged WAV: {e}")))?;
                Some(hasher.finalize_hex())
            }
            None => None,
        };

        Ok((mixer, stats, av_sync, wav_sha))
    }
}

/// One-shot entry point combining multi-track audio mixdown + 4K streaming render
/// + H.264 movie sink + `ffprobe` A/V verification + SHA-256 manifest.
pub fn deliver_video<S: FrameSource>(
    config: DeliveryConfig,
    edit: &NleTimeline,
    source: S,
    mixdown: &MixdownSpec,
    cancel: Arc<AtomicBool>,
    progress: &mut dyn FnMut(&DeliveryProgress),
) -> Result<DeliveryReport, DeliveryError> {
    DeliveryJob::new(config)?
        .with_cancel_token(cancel)
        .deliver(edit, source, mixdown, progress)
}

/// Resolve the staged `ffprobe` binary that ships beside a validated `ffmpeg` executable.
pub fn resolve_ffprobe_for_ffmpeg(ffmpeg: &Path) -> Result<PathBuf, DeliveryError> {
    let ffprobe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    if !ffprobe.is_file() {
        return Err(DeliveryError::ToolUnavailable(format!(
            "staged ffprobe not found beside ffmpeg at {}",
            ffprobe.display()
        )));
    }
    Ok(ffprobe)
}

/// Stream a file through FIPS 180-4 SHA-256 in 64 KiB chunks, returning `(bytes, sha256_hex)`.
pub fn sha256_file(path: &Path) -> Result<(u64, String), DeliveryError> {
    let cancel = AtomicBool::new(false);
    sha256_file_cancellable(path, &cancel, 0)
}

fn sha256_file_cancellable(
    path: &Path,
    cancel: &AtomicBool,
    frames_rendered: u64,
) -> Result<(u64, String), DeliveryError> {
    let mut file = File::open(path)
        .map_err(|e| DeliveryError::Io(format!("open {} for sha256: {e}", path.display())))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(DeliveryError::Cancelled {
                phase: DeliveryPhase::VerifyManifest,
                frames_rendered,
            });
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| DeliveryError::Io(format!("read {} for sha256: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize_hex()))
}

/// Run `ffprobe` on `movie` with bounded stdout/stderr and parse its JSON stream summary.
pub fn probe_movie(ffprobe: &Path, movie: &Path) -> Result<FfprobeMediaInfo, DeliveryError> {
    if !ffprobe.is_file() {
        return Err(DeliveryError::ToolUnavailable(format!(
            "ffprobe {} is not a file",
            ffprobe.display()
        )));
    }
    if !movie.is_file() {
        return Err(DeliveryError::Verification(format!(
            "movie to probe {} does not exist or is not a regular file",
            movie.display()
        )));
    }
    let mut child = Command::new(ffprobe)
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(movie)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            DeliveryError::Verification(format!("spawn ffprobe {}: {e}", ffprobe.display()))
        })?;

    let stderr_handle = child.stderr.take().map(spawn_stderr_tail);
    let stdout_res = match child.stdout.take() {
        Some(mut stdout) => read_bounded(&mut stdout, DEFAULT_FFPROBE_STDOUT_LIMIT_BYTES),
        None => Err(BoundedReadError::Io("ffprobe stdout not piped".into())),
    };

    if matches!(stdout_res, Err(BoundedReadError::LimitExceeded)) {
        let _ = child.kill();
    }
    let status = child.wait();
    let stderr_diag = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let stdout_bytes = match stdout_res {
        Ok(b) => b,
        Err(BoundedReadError::LimitExceeded) => {
            return Err(DeliveryError::Verification(format!(
                "ffprobe stdout exceeded {DEFAULT_FFPROBE_STDOUT_LIMIT_BYTES} byte cap"
            )));
        }
        Err(BoundedReadError::Io(e)) => {
            return Err(DeliveryError::Verification(format!(
                "read ffprobe stdout: {e}"
            )));
        }
    };

    let status = status
        .map_err(|e| DeliveryError::Verification(format!("wait for ffprobe: {e}")))?;
    if !status.success() {
        return Err(DeliveryError::Verification(format!(
            "ffprobe exited with {status}: {stderr_diag}"
        )));
    }

    let json_text = String::from_utf8(stdout_bytes)
        .map_err(|e| DeliveryError::Verification(format!("ffprobe stdout was not UTF-8: {e}")))?;
    parse_ffprobe_json(&json_text)
}

/// Parse `ffprobe -print_format json -show_format -show_streams` output into [`FfprobeMediaInfo`].
pub fn parse_ffprobe_json(json: &str) -> Result<FfprobeMediaInfo, DeliveryError> {
    let root = parse_json_with_options(
        json,
        JsonOptions::strict(DEFAULT_FFPROBE_STDOUT_LIMIT_BYTES, 32),
    )
    .map_err(|e| DeliveryError::Verification(format!("parse ffprobe JSON: {e}")))?;
    let obj = root
        .as_object()
        .ok_or_else(|| DeliveryError::Verification("ffprobe output must be a JSON object".into()))?;

    let (format_name, container_duration_secs) = match obj.get("format").and_then(JsonValue::as_object)
    {
        Some(fmt_obj) => {
            let name = fmt_obj
                .get("format_name")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let dur = fmt_obj.get("duration").and_then(parse_json_f64_or_string);
            (name, dur)
        }
        None => (None, None),
    };

    let streams = obj
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            DeliveryError::Verification("ffprobe JSON is missing 'streams' array".into())
        })?;

    let mut video: Option<ProbedVideoStream> = None;
    let mut audio: Option<ProbedAudioStream> = None;

    for stream_val in streams {
        let Some(stream) = stream_val.as_object() else {
            continue;
        };
        let Some(codec_type) = stream.get("codec_type").and_then(JsonValue::as_str) else {
            continue;
        };
        match codec_type {
            "video" if video.is_none() => {
                let codec_name = stream
                    .get("codec_name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        DeliveryError::Verification("video stream missing codec_name".into())
                    })?
                    .to_string();
                let width = stream
                    .get("width")
                    .and_then(parse_json_u64_or_string)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        DeliveryError::Verification("video stream missing valid width".into())
                    })?;
                let height = stream
                    .get("height")
                    .and_then(parse_json_u64_or_string)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        DeliveryError::Verification("video stream missing valid height".into())
                    })?;
                let pix_fmt = stream
                    .get("pix_fmt")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
                let frame_count = stream
                    .get("nb_read_frames")
                    .and_then(parse_json_u64_or_string)
                    .or_else(|| stream.get("nb_frames").and_then(parse_json_u64_or_string));
                let duration_secs = extract_stream_duration_secs(stream).ok_or_else(|| {
                    DeliveryError::Verification("video stream missing valid duration".into())
                })?;
                video = Some(ProbedVideoStream {
                    codec_name,
                    width,
                    height,
                    pix_fmt,
                    frame_count,
                    duration_secs,
                });
            }
            "audio" if audio.is_none() => {
                let codec_name = stream
                    .get("codec_name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        DeliveryError::Verification("audio stream missing codec_name".into())
                    })?
                    .to_string();
                let sample_rate = stream
                    .get("sample_rate")
                    .and_then(parse_json_u64_or_string)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        DeliveryError::Verification(
                            "audio stream missing valid sample_rate".into(),
                        )
                    })?;
                let channels = stream
                    .get("channels")
                    .and_then(parse_json_u64_or_string)
                    .and_then(|v| u16::try_from(v).ok())
                    .ok_or_else(|| {
                        DeliveryError::Verification("audio stream missing valid channels".into())
                    })?;
                let duration_secs = extract_stream_duration_secs(stream).ok_or_else(|| {
                    DeliveryError::Verification("audio stream missing valid duration".into())
                })?;
                audio = Some(ProbedAudioStream {
                    codec_name,
                    sample_rate,
                    channels,
                    duration_secs,
                });
            }
            _ => {}
        }
    }

    Ok(FfprobeMediaInfo {
        format_name,
        container_duration_secs,
        video,
        audio,
    })
}

/// Fail-closed verification that both video and audio streams are present, match
/// expected dimensions/rate/frame count, and agree in duration within `tolerance_secs`.
pub fn verify_probe_av_sync(
    probe: &FfprobeMediaInfo,
    expected_width: u32,
    expected_height: u32,
    expected_frames: u64,
    fps: u32,
    expected_sample_rate: u32,
    tolerance_secs: f64,
) -> Result<AvDurationCheck, DeliveryError> {
    if fps == 0 || expected_frames == 0 {
        return Err(DeliveryError::Verification(
            "expected fps and frame count must be > 0".into(),
        ));
    }
    if !tolerance_secs.is_finite() || tolerance_secs < 0.0 {
        return Err(DeliveryError::Verification(format!(
            "invalid A/V duration tolerance {tolerance_secs}"
        )));
    }
    let video = probe.video.as_ref().ok_or_else(|| {
        DeliveryError::Verification("delivered movie is missing a video stream".into())
    })?;
    let audio = probe.audio.as_ref().ok_or_else(|| {
        DeliveryError::Verification("delivered movie is missing an audio stream".into())
    })?;

    if (video.width, video.height) != (expected_width, expected_height) {
        return Err(DeliveryError::Verification(format!(
            "probed video resolution {}x{} does not match expected {expected_width}x{expected_height}",
            video.width, video.height
        )));
    }
    if let Some(frames) = video.frame_count
        && frames != expected_frames
    {
        return Err(DeliveryError::Verification(format!(
            "probed video frame count {frames} does not match expected {expected_frames}"
        )));
    }
    if audio.sample_rate != expected_sample_rate {
        return Err(DeliveryError::Verification(format!(
            "probed audio sample rate {} Hz does not match expected {expected_sample_rate} Hz",
            audio.sample_rate
        )));
    }
    if audio.channels != 2 {
        return Err(DeliveryError::Verification(format!(
            "probed audio channel count {} does not match expected stereo (2)",
            audio.channels
        )));
    }
    if !video.duration_secs.is_finite() || video.duration_secs <= 0.0 {
        return Err(DeliveryError::Verification(format!(
            "invalid probed video duration {}",
            video.duration_secs
        )));
    }
    if !audio.duration_secs.is_finite() || audio.duration_secs <= 0.0 {
        return Err(DeliveryError::Verification(format!(
            "invalid probed audio duration {}",
            audio.duration_secs
        )));
    }

    let expected_duration_secs = expected_frames as f64 / f64::from(fps);
    let duration_diff_secs = (video.duration_secs - audio.duration_secs).abs();
    let video_err = (video.duration_secs - expected_duration_secs).abs();
    let audio_err = (audio.duration_secs - expected_duration_secs).abs();

    if duration_diff_secs > tolerance_secs {
        return Err(DeliveryError::Verification(format!(
            "A/V duration mismatch: video {:.6}s vs audio {:.6}s (diff {:.6}s > tolerance {:.6}s)",
            video.duration_secs, audio.duration_secs, duration_diff_secs, tolerance_secs
        )));
    }
    if video_err > tolerance_secs {
        return Err(DeliveryError::Verification(format!(
            "video duration {:.6}s diverges from expected {:.6}s (diff {:.6}s > tolerance {:.6}s)",
            video.duration_secs, expected_duration_secs, video_err, tolerance_secs
        )));
    }
    if audio_err > tolerance_secs {
        return Err(DeliveryError::Verification(format!(
            "audio duration {:.6}s diverges from expected {:.6}s (diff {:.6}s > tolerance {:.6}s)",
            audio.duration_secs, expected_duration_secs, audio_err, tolerance_secs
        )));
    }

    Ok(AvDurationCheck {
        expected_duration_secs,
        video_duration_secs: video.duration_secs,
        audio_duration_secs: audio.duration_secs,
        duration_diff_secs,
        tolerance_secs,
        passed: true,
    })
}

/// Atomically write a [`DeliveryManifest`] as pretty JSON to a validated destination path.
pub fn write_manifest_atomic(
    manifest: &DeliveryManifest,
    path: &Path,
) -> Result<PathBuf, DeliveryError> {
    let dest = validate_output_path(path)?;
    let json = manifest.to_json_pretty()?;
    let mut staged = stage_bytes_synced(&dest, "manifest", json.as_bytes())?;
    let _ = validate_output_path(&dest)?;
    fs::rename(&staged.path, &dest)
        .map_err(|e| DeliveryError::Io(format!("publish manifest {}: {e}", dest.display())))?;
    staged.disarm();
    Ok(dest)
}

/// Validate that `output` is a safe deliverable path:
/// non-empty, no `..` components, has a file name, has an existing real parent
/// directory with no symlink/reparse-point ancestors, and is neither a directory
/// nor a symlink/reparse-point itself.
pub fn validate_output_path(output: &Path) -> Result<PathBuf, DeliveryError> {
    let unsafe_path = |detail: String| {
        DeliveryError::Config(format!("unsafe output path {}: {detail}", output.display()))
    };
    if output.as_os_str().is_empty() {
        return Err(unsafe_path("path is empty".into()));
    }
    if output.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path("path contains a `..` component".into()));
    }
    if output.file_name().is_none() {
        return Err(unsafe_path("path has no file name".into()));
    }
    let abs = std::path::absolute(output)
        .map_err(|e| DeliveryError::Io(format!("resolve output {}: {e}", output.display())))?;
    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| unsafe_path("path has no parent directory".into()))?;
    for ancestor in parent.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        let meta = match fs::symlink_metadata(ancestor) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(DeliveryError::Config(format!(
                    "output directory {} does not exist",
                    parent.display()
                )));
            }
            Err(e) => {
                return Err(DeliveryError::Io(format!(
                    "inspect {}: {e}",
                    ancestor.display()
                )));
            }
        };
        if is_link(&meta) {
            return Err(unsafe_path(format!(
                "{} is a symbolic link or reparse point",
                ancestor.display()
            )));
        }
        if !meta.is_dir() {
            return Err(unsafe_path(format!(
                "{} is not a directory",
                ancestor.display()
            )));
        }
    }
    match fs::symlink_metadata(&abs) {
        Ok(meta) if is_link(&meta) => Err(unsafe_path("destination is a symbolic link".into())),
        Ok(meta) if meta.is_dir() => Err(DeliveryError::Config(format!(
            "output {} is a directory",
            output.display()
        ))),
        Ok(_) => Ok(abs),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(abs),
        Err(e) => Err(DeliveryError::Io(format!("inspect {}: {e}", abs.display()))),
    }
}

#[cfg(windows)]
fn is_link(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn validate_mixdown_alignment(
    mixdown: &MixdownSpec,
    render_fps: u32,
    edit_frames: u64,
    range: &Range<u64>,
) -> Result<(), DeliveryError> {
    mixdown
        .validate()
        .map_err(|e| DeliveryError::AudioMixdown(format!("invalid mixdown spec: {e}")))?;
    let expected_rate = VideoRate::integer(render_fps);
    let exact_fps_match = u128::from(mixdown.fps.num)
        == u128::from(expected_rate.num) * u128::from(mixdown.fps.den);
    if !exact_fps_match {
        return Err(DeliveryError::Config(format!(
            "mixdown fps {}/{} does not match render fps {render_fps}",
            mixdown.fps.num, mixdown.fps.den
        )));
    }
    if range.start == 0 && range.end == edit_frames {
        if mixdown.total_frames != edit_frames {
            return Err(DeliveryError::Config(format!(
                "mixdown total_frames ({}) does not match edit frames ({edit_frames})",
                mixdown.total_frames
            )));
        }
    } else if mixdown.total_frames < range.end {
        return Err(DeliveryError::Config(format!(
            "mixdown total_frames ({}) is shorter than render range end ({})",
            mixdown.total_frames, range.end
        )));
    }
    Ok(())
}

const MIX_CANCELLED_SENTINEL: &str = "__forge_delivery_mix_cancelled__";

/// RAII guard that removes a reserved staging file on drop unless disarmed after publish.
struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed && !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn reserve_staging(dest: &Path, role: &str) -> Result<StagingGuard, DeliveryError> {
    let parent = dest
        .parent()
        .ok_or_else(|| DeliveryError::Config("output path has no parent directory".into()))?;
    if dest.file_name().is_none() {
        return Err(DeliveryError::Config("output path has no file name".into()));
    }
    for _ in 0..STAGING_ATTEMPTS {
        let n = NEXT_DELIVER_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".forge-deliver-{}-{n}-{role}{DELIVERY_STAGING_SUFFIX}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_file) => {
                return Ok(StagingGuard { path, armed: true });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(DeliveryError::Io(format!(
                    "reserve staging file {}: {e}",
                    path.display()
                )));
            }
        }
    }
    Err(DeliveryError::Io("no free delivery staging file name".into()))
}

fn stage_bytes_synced(
    dest: &Path,
    role: &str,
    bytes: &[u8],
) -> Result<StagingGuard, DeliveryError> {
    let guard = reserve_staging(dest, role)?;
    let mut file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&guard.path)
        .map_err(|e| {
            DeliveryError::Io(format!("open staging file {}: {e}", guard.path.display()))
        })?;
    file.write_all(bytes).map_err(|e| {
        DeliveryError::Io(format!("write staging file {}: {e}", guard.path.display()))
    })?;
    file.sync_all().map_err(|e| {
        DeliveryError::Io(format!("sync staging file {}: {e}", guard.path.display()))
    })?;
    Ok(guard)
}

enum BoundedReadError {
    LimitExceeded,
    Io(String),
}

fn read_bounded<R: Read>(reader: &mut R, limit: usize) -> Result<Vec<u8>, BoundedReadError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| BoundedReadError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > limit {
            return Err(BoundedReadError::LimitExceeded);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn spawn_stderr_tail(mut err: ChildStderr) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = err.read(&mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > DEFAULT_FFPROBE_STDERR_LIMIT_BYTES {
                tail.drain(..tail.len() - DEFAULT_FFPROBE_STDERR_LIMIT_BYTES);
            }
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    })
}

fn parse_json_f64_or_string(v: &JsonValue) -> Option<f64> {
    match v {
        JsonValue::Float(f) if f.is_finite() => Some(*f),
        JsonValue::Int(i) => Some(*i as f64),
        JsonValue::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
                return None;
            }
            let parsed: f64 = trimmed.parse().ok()?;
            parsed.is_finite().then_some(parsed)
        }
        _ => None,
    }
}

fn parse_json_u64_or_string(v: &JsonValue) -> Option<u64> {
    match v {
        JsonValue::Int(i) => u64::try_from(*i).ok(),
        JsonValue::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
                return None;
            }
            trimmed.parse::<u64>().ok()
        }
        _ => None,
    }
}

fn extract_stream_duration_secs(stream: &BTreeMap<String, JsonValue>) -> Option<f64> {
    if let Some(d) = stream.get("duration").and_then(parse_json_f64_or_string)
        && d > 0.0
    {
        return Some(d);
    }
    let duration_ts = stream.get("duration_ts").and_then(parse_json_u64_or_string)?;
    let tb = stream.get("time_base").and_then(JsonValue::as_str)?;
    let (num_s, den_s) = tb.split_once('/')?;
    let num: f64 = num_s.trim().parse().ok()?;
    let den: f64 = den_s.trim().parse().ok()?;
    if !num.is_finite() || !den.is_finite() || num <= 0.0 || den <= 0.0 {
        return None;
    }
    let secs = (duration_ts as f64) * num / den;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn json_u64(v: u64, field: &str) -> Result<JsonValue, DeliveryError> {
    i64::try_from(v)
        .map(JsonValue::Int)
        .map_err(|_| DeliveryError::Io(format!("manifest field '{field}' exceeds i64")))
}

fn json_f64(v: f64, field: &str) -> Result<JsonValue, DeliveryError> {
    if !v.is_finite() {
        return Err(DeliveryError::Io(format!(
            "manifest field '{field}' is non-finite"
        )));
    }
    Ok(JsonValue::Float(if v == 0.0 { 0.0 } else { v }))
}

fn req_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a str, DeliveryError> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| DeliveryError::Verification(format!("manifest missing string '{key}'")))
}

fn opt_str(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, DeliveryError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| {
                DeliveryError::Verification(format!("manifest field '{key}' must be string or null"))
            }),
    }
}

fn req_u32(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u32, DeliveryError> {
    obj.get(key)
        .and_then(JsonValue::as_u32)
        .ok_or_else(|| DeliveryError::Verification(format!("manifest missing u32 '{key}'")))
}

fn req_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, DeliveryError> {
    obj.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| DeliveryError::Verification(format!("manifest missing u64 '{key}'")))
}

fn req_f64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<f64, DeliveryError> {
    obj.get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| DeliveryError::Verification(format!("manifest missing finite float '{key}'")))
}

fn opt_f64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<f64>, DeliveryError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| {
            DeliveryError::Verification(format!(
                "manifest field '{key}' must be finite float or null"
            ))
        }),
    }
}

fn req_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, DeliveryError> {
    obj.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| DeliveryError::Verification(format!("manifest missing bool '{key}'")))
}
