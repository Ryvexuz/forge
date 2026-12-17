//! Backend-agnostic Broadsword codec types, configuration, capability reporting, errors, and traits.

use std::fmt;

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

/// Video codecs represented across Broadsword's codec layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    Av1,
    Vp9,
    Vp8,
    Ffv1,
    Mjpeg,
    H264,
    Hevc,
}

impl VideoCodec {
    /// All video codecs in deterministic capability-report order.
    pub const ALL: [Self; 7] = [
        Self::Av1,
        Self::Vp9,
        Self::Vp8,
        Self::Ffv1,
        Self::Mjpeg,
        Self::H264,
        Self::Hevc,
    ];

    /// Returns `true` for royalty-free video codecs always eligible for `FfmpegRoyaltyFree`.
    #[must_use]
    pub const fn is_royalty_free(self) -> bool {
        matches!(
            self,
            Self::Av1 | Self::Vp9 | Self::Vp8 | Self::Ffv1 | Self::Mjpeg
        )
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Av1 => "av1",
            Self::Vp9 => "vp9",
            Self::Vp8 => "vp8",
            Self::Ffv1 => "ffv1",
            Self::Mjpeg => "mjpeg",
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

impl fmt::Display for VideoCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Audio codecs represented across Broadsword's codec layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    Opus,
    Flac,
    Vorbis,
    PcmS16Le,
    PcmF32Le,
    Aac,
}

impl AudioCodec {
    /// All audio codecs in deterministic capability-report order.
    pub const ALL: [Self; 6] = [
        Self::Opus,
        Self::Flac,
        Self::Vorbis,
        Self::PcmS16Le,
        Self::PcmF32Le,
        Self::Aac,
    ];

    /// Returns `true` for royalty-free audio codecs always eligible for `FfmpegRoyaltyFree`.
    #[must_use]
    pub const fn is_royalty_free(self) -> bool {
        matches!(
            self,
            Self::Opus | Self::Flac | Self::Vorbis | Self::PcmS16Le | Self::PcmF32Le
        )
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Flac => "flac",
            Self::Vorbis => "vorbis",
            Self::PcmS16Le => "pcm_s16le",
            Self::PcmF32Le => "pcm_f32le",
            Self::Aac => "aac",
        }
    }
}

impl fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Unified video or audio codec identifier used by capabilities and error reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecId {
    Video(VideoCodec),
    Audio(AudioCodec),
}

impl CodecId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video(v) => v.as_str(),
            Self::Audio(a) => a.as_str(),
        }
    }
}

impl From<VideoCodec> for CodecId {
    fn from(v: VideoCodec) -> Self {
        Self::Video(v)
    }
}

impl From<AudioCodec> for CodecId {
    fn from(a: AudioCodec) -> Self {
        Self::Audio(a)
    }
}

impl fmt::Display for CodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Identifier of a concrete Broadsword codec backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecBackendId {
    Nvdec,
    VaApi,
    MediaFoundation,
    OpenH264Cisco,
    FfmpegRoyaltyFree,
    /// Temporary last-resort H.264/HEVC/AAC decode fallback registered in WP-2; deleted by WP-1b.
    FfmpegBundledLegacy,
}

impl CodecBackendId {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nvdec => "nvdec",
            Self::VaApi => "vaapi",
            Self::MediaFoundation => "mf",
            Self::OpenH264Cisco => "openh264-cisco",
            Self::FfmpegRoyaltyFree => "ffmpeg-royalty-free",
            Self::FfmpegBundledLegacy => "ffmpeg-bundled-legacy",
        }
    }
}

impl fmt::Display for CodecBackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Codec operation direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecDirection {
    Decode,
    Encode,
}

impl fmt::Display for CodecDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode => f.write_str("decode"),
            Self::Encode => f.write_str("encode"),
        }
    }
}

/// Policy controlling backend selection in [`crate::codec::CodecRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodecPolicy {
    /// Forces `FfmpegRoyaltyFree` for royalty-free codecs (deterministic golden-image tests).
    pub force_software_ffmpeg: bool,
    /// Permits using the opt-in Cisco OpenH264 runtime binary when installed and verified.
    pub allow_cisco_openh264: bool,
}

/// Rational number (`num / den`) for timebases and framerates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rational {
    pub num: i32,
    pub den: i32,
}

impl Rational {
    pub const fn new(num: i32, den: i32) -> Self {
        Self { num, den }
    }
}

/// Video colorimetry metadata carried across container and codec layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorMetadata {
    /// ISO/IEC 23091-4 / H.273 colour primaries code (e.g. 1 = BT.709, 9 = BT.2020).
    pub primaries: Option<u8>,
    /// ISO/IEC 23091-4 / H.273 transfer characteristics code (e.g. 1 = BT.709, 13 = sRGB).
    pub transfer: Option<u8>,
    /// ISO/IEC 23091-4 / H.273 matrix coefficients code (e.g. 1 = BT.709, 5/6 = BT.601).
    pub matrix: Option<u8>,
    /// `Some(true)` for full-range (0..255), `Some(false)` for limited/MPEG range (16..235).
    pub full_range: Option<bool>,
}

/// Stream configuration for opening a [`VideoDecoder`] or [`VideoEncoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStreamConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub time_base: Rational,
    pub framerate: Option<Rational>,
    pub bitrate_kbps: Option<u32>,
    pub gop_size: Option<u32>,
    pub extradata: Vec<u8>,
    pub color: Option<ColorMetadata>,
    pub limits: DecodeLimits,
}

impl VideoStreamConfig {
    /// Convenience constructor for decoding a video stream with explicit `DecodeLimits`.
    #[must_use]
    pub fn decode(codec: VideoCodec, width: u32, height: u32, limits: DecodeLimits) -> Self {
        Self {
            codec,
            width,
            height,
            time_base: Rational::new(1, 30),
            framerate: None,
            bitrate_kbps: None,
            gop_size: None,
            extradata: Vec::new(),
            color: None,
            limits,
        }
    }

    /// Convenience constructor for encoding a video stream at `fps` frames per second.
    #[must_use]
    pub fn encode(codec: VideoCodec, width: u32, height: u32, fps: u32) -> Self {
        let fps_i32 = i32::try_from(fps.max(1)).unwrap_or(30);
        Self {
            codec,
            width,
            height,
            time_base: Rational::new(1, fps_i32),
            framerate: Some(Rational::new(fps_i32, 1)),
            bitrate_kbps: None,
            gop_size: Some(if codec == VideoCodec::Ffv1 { 1 } else { 30 }),
            extradata: Vec::new(),
            color: None,
            limits: DecodeLimits::standard_4k(),
        }
    }
}

/// Stream configuration for opening an [`AudioDecoder`] or [`AudioEncoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamConfig {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: AudioSampleFormat,
    pub bitrate_kbps: Option<u32>,
    pub extradata: Vec<u8>,
    pub limits: DecodeLimits,
}

impl AudioStreamConfig {
    /// Convenience constructor for decoding an audio stream with explicit `DecodeLimits`.
    #[must_use]
    pub fn decode(
        codec: AudioCodec,
        sample_rate: u32,
        channels: u16,
        limits: DecodeLimits,
    ) -> Self {
        Self {
            codec,
            sample_rate,
            channels,
            sample_format: AudioSampleFormat::I16,
            bitrate_kbps: None,
            extradata: Vec::new(),
            limits,
        }
    }

    /// Convenience constructor for encoding an audio stream.
    #[must_use]
    pub fn encode(
        codec: AudioCodec,
        sample_rate: u32,
        channels: u16,
        sample_format: AudioSampleFormat,
    ) -> Self {
        Self {
            codec,
            sample_rate,
            channels,
            sample_format,
            bitrate_kbps: None,
            extradata: Vec::new(),
            limits: DecodeLimits::standard_4k(),
        }
    }
}

/// Borrowed compressed elementary packet passed into decoders or muxers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedPacket<'a> {
    pub data: &'a [u8],
    pub pts: i64,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub is_keyframe: bool,
}

/// Metadata for a packet pulled from an encoder into a caller-owned `Vec<u8>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketMeta {
    pub pts: i64,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub is_keyframe: bool,
}

/// Availability state reported for a single backend on a `(codec, direction)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendStatus {
    Available { hw: bool },
    MissingLibrary,
    NoHardware,
    UnsupportedProfile,
    OptInNotInstalled,
    DisabledByPolicy,
}

/// Probe result returned by a single backend entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendProbe {
    pub status: BackendStatus,
    pub detail: String,
    pub version: Option<String>,
}

impl BackendProbe {
    #[must_use]
    pub fn available(hw: bool, version: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status: BackendStatus::Available { hw },
            detail: detail.into(),
            version: Some(version.into()),
        }
    }

    #[must_use]
    pub fn unavailable(status: BackendStatus, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
            version: None,
        }
    }
}

/// Recorded probe attempt for one backend during capability inspection or open().
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendAttempt {
    pub backend: CodecBackendId,
    pub status: BackendStatus,
    pub detail: String,
    pub version: Option<String>,
}

/// Capability entry for one `(codec, direction)` pair reported by [`crate::codec::CodecRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecCapability {
    pub codec: CodecId,
    pub direction: CodecDirection,
    pub selected: Option<CodecBackendId>,
    pub attempts: Vec<BackendAttempt>,
}

/// Errors returned by Broadsword's codec layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    Unavailable {
        codec: CodecId,
        direction: CodecDirection,
        attempts: Vec<BackendAttempt>,
        guidance: String,
    },
    LimitsExceeded(String),
    InvalidBitstream(String),
    UnsupportedProfile(String),
    BackendFailed {
        backend: CodecBackendId,
        detail: String,
    },
    Container(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable {
                codec,
                direction,
                attempts,
                guidance,
            } => {
                write!(f, "no backend available for {codec} {direction} (tried ")?;
                for (i, a) in attempts.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}: {:?} ({})", a.backend, a.status, a.detail)?;
                }
                write!(f, "). {guidance}")
            }
            Self::LimitsExceeded(msg) => write!(f, "codec DecodeLimits exceeded: {msg}"),
            Self::InvalidBitstream(msg) => write!(f, "invalid codec bitstream: {msg}"),
            Self::UnsupportedProfile(msg) => write!(f, "unsupported codec profile: {msg}"),
            Self::BackendFailed { backend, detail } => {
                write!(f, "codec backend `{backend}` failed: {detail}")
            }
            Self::Container(msg) => write!(f, "container error: {msg}"),
        }
    }
}

impl std::error::Error for CodecError {}

/// Backend-agnostic video decoder trait.
pub trait VideoDecoder: Send {
    fn backend(&self) -> CodecBackendId;
    fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError>;
    /// Reuses `out` buffers (zero per-frame heap churn).
    fn pull_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError>;
    fn flush(&mut self) -> Result<(), CodecError>;
}

/// Backend-agnostic audio decoder trait.
pub trait AudioDecoder: Send {
    fn backend(&self) -> CodecBackendId;
    fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError>;
    fn pull_audio(&mut self, out: &mut AudioBuffer) -> Result<bool, CodecError>;
    fn flush(&mut self) -> Result<(), CodecError>;
}

/// Backend-agnostic video encoder trait.
pub trait VideoEncoder: Send {
    fn backend(&self) -> CodecBackendId;
    fn push_frame(&mut self, frame: &VideoFrame) -> Result<(), CodecError>;
    fn pull_packet(&mut self, out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError>;
    fn finish(&mut self) -> Result<(), CodecError>;
    /// Global codec header (`extradata`) for container muxing, if any.
    fn extradata(&self) -> &[u8] {
        &[]
    }
}

/// Backend-agnostic audio encoder trait.
pub trait AudioEncoder: Send {
    fn backend(&self) -> CodecBackendId;
    fn push_audio(&mut self, buf: &AudioBuffer) -> Result<(), CodecError>;
    fn pull_packet(&mut self, out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError>;
    fn finish(&mut self) -> Result<(), CodecError>;
    /// Global codec header (`extradata`) for container muxing, if any.
    fn extradata(&self) -> &[u8] {
        &[]
    }
}
