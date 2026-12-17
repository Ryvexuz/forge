//! Temporary last-resort decode-only `FfmpegBundledLegacy` backend for H.264, HEVC, and AAC.
//!
//! Registered in WP-2 so WP-6a–d can land safely in parallel with (or before) WP-3/4/5 without
//! creating any H.264/HEVC/AAC decode gap against the pre-strip FFmpeg SDK.
//!
//! Policy invariants:
//! - Strictly **decode-only** (never encodes any codec).
//! - Always **last resort** behind `Nvdec`, `VaApi`, `MediaFoundation`, and opt-in `OpenH264Cisco`.
//! - Never selected by `CodecPolicy::force_software_ffmpeg` (which applies to royalty-free codecs only).
//! - **Deleted completely by WP-1b** once OS/GPU decoders land and Lazlo approves Q5.

use crate::codec::backends::BackendEntry;
use crate::codec::backends::ffmpeg::{FfmpegAudioDecoder, FfmpegVideoDecoder};
use crate::codec::types::{
    AudioCodec, AudioDecoder, AudioStreamConfig, BackendProbe, BackendStatus, CodecBackendId,
    CodecDirection, CodecError, CodecPolicy, VideoCodec, VideoDecoder, VideoStreamConfig,
};
use crate::ffmpeg_native::FfmpegNative;

pub(crate) const BACKEND_ENTRY: BackendEntry = BackendEntry {
    id: CodecBackendId::FfmpegBundledLegacy,
    name: "ffmpeg-bundled-legacy",
    probe_video,
    probe_audio,
    create_video_decoder: Some(create_video_decoder),
    create_audio_decoder: Some(create_audio_decoder),
    create_video_encoder: None,
    create_audio_encoder: None,
};

fn legacy_video_decoder_name(codec: VideoCodec) -> Option<&'static str> {
    match codec {
        VideoCodec::H264 => Some("h264"),
        VideoCodec::Hevc => Some("hevc"),
        VideoCodec::Av1
        | VideoCodec::Vp9
        | VideoCodec::Vp8
        | VideoCodec::Ffv1
        | VideoCodec::Mjpeg => None,
    }
}

fn legacy_audio_decoder_name(codec: AudioCodec) -> Option<&'static str> {
    match codec {
        AudioCodec::Aac => Some("aac"),
        AudioCodec::Opus
        | AudioCodec::Flac
        | AudioCodec::Vorbis
        | AudioCodec::PcmS16Le
        | AudioCodec::PcmF32Le => None,
    }
}

fn probe_video(codec: VideoCodec, direction: CodecDirection, _policy: CodecPolicy) -> BackendProbe {
    if direction != CodecDirection::Decode {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            "FfmpegBundledLegacy is temporary decode-only fallback",
        );
    }
    let Some(name) = legacy_video_decoder_name(codec) else {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            format!("`{codec}` is not covered by temporary FfmpegBundledLegacy"),
        );
    };
    let ff = match FfmpegNative::global() {
        Ok(ff) => ff,
        Err(e) => {
            return BackendProbe::unavailable(
                BackendStatus::MissingLibrary,
                format!("staged FFmpeg unavailable: {e}"),
            );
        }
    };
    if ff.has_decoder(name).unwrap_or(false) {
        BackendProbe::available(
            false,
            format!("avcodec {}", ff.info().versions.avcodec),
            format!("temporary pre-WP-1b legacy software decode via `{name}`"),
        )
    } else {
        BackendProbe::unavailable(
            BackendStatus::MissingLibrary,
            format!("bundled FFmpeg decoder `{name}` not present (stripped or absent)"),
        )
    }
}

fn probe_audio(codec: AudioCodec, direction: CodecDirection, _policy: CodecPolicy) -> BackendProbe {
    if direction != CodecDirection::Decode {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            "FfmpegBundledLegacy is temporary decode-only fallback",
        );
    }
    let Some(name) = legacy_audio_decoder_name(codec) else {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            format!("`{codec}` is not covered by temporary FfmpegBundledLegacy"),
        );
    };
    let ff = match FfmpegNative::global() {
        Ok(ff) => ff,
        Err(e) => {
            return BackendProbe::unavailable(
                BackendStatus::MissingLibrary,
                format!("staged FFmpeg unavailable: {e}"),
            );
        }
    };
    if ff.has_decoder(name).unwrap_or(false) {
        BackendProbe::available(
            false,
            format!("avcodec {}", ff.info().versions.avcodec),
            format!("temporary pre-WP-1b legacy software decode via `{name}`"),
        )
    } else {
        BackendProbe::unavailable(
            BackendStatus::MissingLibrary,
            format!("bundled FFmpeg decoder `{name}` not present (stripped or absent)"),
        )
    }
}

fn create_video_decoder(
    config: &VideoStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn VideoDecoder>, CodecError> {
    let name = legacy_video_decoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` is not supported by FfmpegBundledLegacy",
            config.codec
        ))
    })?;
    let dec = FfmpegVideoDecoder::open(CodecBackendId::FfmpegBundledLegacy, name, config)?;
    Ok(Box::new(dec))
}

fn create_audio_decoder(
    config: &AudioStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn AudioDecoder>, CodecError> {
    let name = legacy_audio_decoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` is not supported by FfmpegBundledLegacy",
            config.codec
        ))
    })?;
    let dec = FfmpegAudioDecoder::open(CodecBackendId::FfmpegBundledLegacy, name, config)?;
    Ok(Box::new(dec))
}
