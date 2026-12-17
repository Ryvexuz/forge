//! Single backend registration point for Broadsword's codec layer.
//!
//! Later backend work packages (WP-3 NVDEC, WP-4 VA-API, WP-5 Media Foundation,
//! WP-6e Cisco OpenH264) each add one self-contained backend file plus its registration
//! entry here, keeping `codec/mod.rs` and `codec/registry.rs` untouched (rebase on landing
//! when multiple backend WPs land in parallel).

use crate::codec::types::{
    AudioCodec, AudioDecoder, AudioEncoder, AudioStreamConfig, BackendProbe, CodecBackendId,
    CodecDirection, CodecError, CodecPolicy, VideoCodec, VideoDecoder, VideoEncoder,
    VideoStreamConfig,
};

#[path = "ffmpeg.rs"]
pub(crate) mod ffmpeg;
#[path = "ffmpeg_legacy.rs"]
pub(crate) mod ffmpeg_legacy;
#[path = "nvdec.rs"]
pub(crate) mod nvdec;
#[path = "vaapi.rs"]
pub(crate) mod vaapi;

pub(crate) type ProbeVideoFn = fn(VideoCodec, CodecDirection, CodecPolicy) -> BackendProbe;
pub(crate) type ProbeAudioFn = fn(AudioCodec, CodecDirection, CodecPolicy) -> BackendProbe;
pub(crate) type CreateVideoDecoderFn =
    fn(&VideoStreamConfig, CodecPolicy) -> Result<Box<dyn VideoDecoder>, CodecError>;
pub(crate) type CreateAudioDecoderFn =
    fn(&AudioStreamConfig, CodecPolicy) -> Result<Box<dyn AudioDecoder>, CodecError>;
pub(crate) type CreateVideoEncoderFn =
    fn(&VideoStreamConfig, CodecPolicy) -> Result<Box<dyn VideoEncoder>, CodecError>;
pub(crate) type CreateAudioEncoderFn =
    fn(&AudioStreamConfig, CodecPolicy) -> Result<Box<dyn AudioEncoder>, CodecError>;

pub(crate) struct BackendEntry {
    pub id: CodecBackendId,
    pub name: &'static str,
    pub probe_video: ProbeVideoFn,
    pub probe_audio: ProbeAudioFn,
    pub create_video_decoder: Option<CreateVideoDecoderFn>,
    pub create_audio_decoder: Option<CreateAudioDecoderFn>,
    pub create_video_encoder: Option<CreateVideoEncoderFn>,
    pub create_audio_encoder: Option<CreateAudioEncoderFn>,
}

static REGISTERED_BACKENDS: &[BackendEntry] = &[
    ffmpeg::BACKEND_ENTRY,
    ffmpeg_legacy::BACKEND_ENTRY,
    nvdec::BACKEND_ENTRY,
    vaapi::BACKEND_ENTRY,
];

/// Returns all codec backends compiled and registered in this build.
pub(crate) fn registered_backends() -> &'static [BackendEntry] {
    REGISTERED_BACKENDS
}

/// Looks up a registered backend entry by [`CodecBackendId`].
pub(crate) fn find_backend(id: CodecBackendId) -> Option<&'static BackendEntry> {
    registered_backends().iter().find(|entry| entry.id == id)
}
