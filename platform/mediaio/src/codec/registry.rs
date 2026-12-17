//! Deterministic hardware-first codec backend selection, probing, and capability registry.

use std::sync::OnceLock;

use crate::codec::backends::{BackendEntry, find_backend};
use crate::codec::types::{
    AudioCodec, AudioDecoder, AudioEncoder, AudioStreamConfig, BackendAttempt, BackendStatus,
    CodecBackendId, CodecCapability, CodecDirection, CodecError, CodecId, CodecPolicy, VideoCodec,
    VideoDecoder, VideoEncoder, VideoStreamConfig,
};

static GLOBAL_REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();

fn env_is_truthy(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

/// Process-wide or isolated codec backend registry applying Broadsword's hardware-first policy.
#[derive(Debug, Clone)]
pub struct CodecRegistry {
    policy: CodecPolicy,
    capabilities: Vec<CodecCapability>,
}

impl CodecRegistry {
    /// Returns the process-cached registry using the default policy (honoring
    /// `BROADSWORD_FORCE_SW_CODECS=1` for deterministic software decoding of royalty-free codecs).
    #[must_use]
    pub fn global() -> &'static Self {
        GLOBAL_REGISTRY.get_or_init(|| {
            let policy = CodecPolicy {
                force_software_ffmpeg: env_is_truthy("BROADSWORD_FORCE_SW_CODECS"),
                allow_cisco_openh264: false,
            };
            Self::probe_with(policy)
        })
    }

    /// Probes every registered backend under an explicit [`CodecPolicy`] (used for isolated
    /// golden-image tests and Desktop Studio settings toggles).
    #[must_use]
    pub fn probe_with(policy: CodecPolicy) -> Self {
        let mut capabilities = Vec::new();
        for codec in VideoCodec::ALL {
            for direction in [CodecDirection::Decode, CodecDirection::Encode] {
                capabilities.push(probe_video_capability(codec, direction, policy));
            }
        }
        for codec in AudioCodec::ALL {
            for direction in [CodecDirection::Decode, CodecDirection::Encode] {
                capabilities.push(probe_audio_capability(codec, direction, policy));
            }
        }
        Self {
            policy,
            capabilities,
        }
    }

    #[must_use]
    pub const fn policy(&self) -> CodecPolicy {
        self.policy
    }

    /// Returns the full capability matrix for all codecs and directions.
    #[must_use]
    pub fn capabilities(&self) -> &[CodecCapability] {
        &self.capabilities
    }

    /// Looks up the capability entry for a specific `(codec, direction)` pair.
    #[must_use]
    pub fn capability(
        &self,
        codec: CodecId,
        direction: CodecDirection,
    ) -> Option<&CodecCapability> {
        self.capabilities
            .iter()
            .find(|c| c.codec == codec && c.direction == direction)
    }

    /// Returns the selected backend ID for `(codec, direction)`, if any is available.
    #[must_use]
    pub fn selected_backend(
        &self,
        codec: CodecId,
        direction: CodecDirection,
    ) -> Option<CodecBackendId> {
        self.capability(codec, direction).and_then(|c| c.selected)
    }

    /// Returns `(backend_id, version_string)` for the selected backend, if available.
    #[must_use]
    pub fn backend_version(
        &self,
        codec: CodecId,
        direction: CodecDirection,
    ) -> Option<(CodecBackendId, String)> {
        let cap = self.capability(codec, direction)?;
        let selected = cap.selected?;
        let attempt = cap.attempts.iter().find(|a| a.backend == selected)?;
        let ver = attempt
            .version
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        Some((selected, ver))
    }

    /// Opens a [`VideoDecoder`] using the deterministic priority order for `config.codec`.
    pub fn open_video_decoder(
        &self,
        config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        if config.width > 0 && config.height > 0 {
            config
                .limits
                .check_dimensions(config.width, config.height, 4)
                .map_err(CodecError::LimitsExceeded)?;
        }
        let codec_id = CodecId::Video(config.codec);
        let cap = self.capability(codec_id, CodecDirection::Decode);
        let mut attempts = Vec::new();
        for &backend_id in video_selection_order(config.codec, CodecDirection::Decode, self.policy)
        {
            if let Some(entry) = find_backend(backend_id) {
                let probe = (entry.probe_video)(config.codec, CodecDirection::Decode, self.policy);
                if matches!(probe.status, BackendStatus::Available { .. })
                    && let Some(create) = entry.create_video_decoder
                {
                    match create(config, self.policy) {
                        Ok(dec) => return Ok(dec),
                        Err(CodecError::LimitsExceeded(msg)) => {
                            return Err(CodecError::LimitsExceeded(msg));
                        }
                        Err(err) => {
                            attempts.push(BackendAttempt {
                                backend: backend_id,
                                status: BackendStatus::UnsupportedProfile,
                                detail: format!("open failed: {err}"),
                                version: probe.version,
                            });
                            continue;
                        }
                    }
                }
                attempts.push(BackendAttempt {
                    backend: backend_id,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                });
            } else {
                attempts.push(unregistered_attempt(backend_id, self.policy));
            }
        }
        if attempts.is_empty()
            && let Some(c) = cap
        {
            attempts = c.attempts.clone();
        }
        Err(CodecError::Unavailable {
            codec: codec_id,
            direction: CodecDirection::Decode,
            attempts,
            guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
        })
    }

    /// Opens a [`VideoDecoder`] pinned explicitly to `backend` (for hardware-specific tests
    /// such as targeting VA-API on dual-GPU hosts without falling back).
    pub fn open_video_decoder_with_backend(
        &self,
        backend: CodecBackendId,
        config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        if config.width > 0 && config.height > 0 {
            config
                .limits
                .check_dimensions(config.width, config.height, 4)
                .map_err(CodecError::LimitsExceeded)?;
        }
        let codec_id = CodecId::Video(config.codec);
        let entry =
            require_registered_backend(backend, codec_id, CodecDirection::Decode, self.policy)?;
        let probe = (entry.probe_video)(config.codec, CodecDirection::Decode, self.policy);
        if !matches!(probe.status, BackendStatus::Available { .. }) {
            return Err(CodecError::Unavailable {
                codec: codec_id,
                direction: CodecDirection::Decode,
                attempts: vec![BackendAttempt {
                    backend,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                }],
                guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
            });
        }
        let create = entry
            .create_video_decoder
            .ok_or_else(|| CodecError::Unavailable {
                codec: codec_id,
                direction: CodecDirection::Decode,
                attempts: vec![BackendAttempt {
                    backend,
                    status: BackendStatus::UnsupportedProfile,
                    detail: format!("backend `{}` does not implement video decode", entry.name),
                    version: probe.version,
                }],
                guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
            })?;
        create(config, self.policy)
    }

    /// Opens an [`AudioDecoder`] using the deterministic priority order for `config.codec`.
    pub fn open_audio_decoder(
        &self,
        config: &AudioStreamConfig,
    ) -> Result<Box<dyn AudioDecoder>, CodecError> {
        if config.channels > 0 && config.sample_rate > 0 {
            config
                .limits
                .check_audio(
                    config.channels,
                    config.sample_rate,
                    1,
                    usize::from(config.channels) * 4,
                )
                .map_err(CodecError::LimitsExceeded)?;
        }
        let codec_id = CodecId::Audio(config.codec);
        let mut attempts = Vec::new();
        for &backend_id in audio_selection_order(config.codec, CodecDirection::Decode, self.policy)
        {
            if let Some(entry) = find_backend(backend_id) {
                let probe = (entry.probe_audio)(config.codec, CodecDirection::Decode, self.policy);
                if matches!(probe.status, BackendStatus::Available { .. })
                    && let Some(create) = entry.create_audio_decoder
                {
                    match create(config, self.policy) {
                        Ok(dec) => return Ok(dec),
                        Err(CodecError::LimitsExceeded(msg)) => {
                            return Err(CodecError::LimitsExceeded(msg));
                        }
                        Err(err) => {
                            attempts.push(BackendAttempt {
                                backend: backend_id,
                                status: BackendStatus::UnsupportedProfile,
                                detail: format!("open failed: {err}"),
                                version: probe.version,
                            });
                            continue;
                        }
                    }
                }
                attempts.push(BackendAttempt {
                    backend: backend_id,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                });
            } else {
                attempts.push(unregistered_attempt(backend_id, self.policy));
            }
        }
        Err(CodecError::Unavailable {
            codec: codec_id,
            direction: CodecDirection::Decode,
            attempts,
            guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
        })
    }

    /// Opens an [`AudioDecoder`] pinned explicitly to `backend`.
    pub fn open_audio_decoder_with_backend(
        &self,
        backend: CodecBackendId,
        config: &AudioStreamConfig,
    ) -> Result<Box<dyn AudioDecoder>, CodecError> {
        if config.channels > 0 && config.sample_rate > 0 {
            config
                .limits
                .check_audio(
                    config.channels,
                    config.sample_rate,
                    1,
                    usize::from(config.channels) * 4,
                )
                .map_err(CodecError::LimitsExceeded)?;
        }
        let codec_id = CodecId::Audio(config.codec);
        let entry =
            require_registered_backend(backend, codec_id, CodecDirection::Decode, self.policy)?;
        let probe = (entry.probe_audio)(config.codec, CodecDirection::Decode, self.policy);
        if !matches!(probe.status, BackendStatus::Available { .. }) {
            return Err(CodecError::Unavailable {
                codec: codec_id,
                direction: CodecDirection::Decode,
                attempts: vec![BackendAttempt {
                    backend,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                }],
                guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
            });
        }
        let create = entry
            .create_audio_decoder
            .ok_or_else(|| CodecError::Unavailable {
                codec: codec_id,
                direction: CodecDirection::Decode,
                attempts: vec![BackendAttempt {
                    backend,
                    status: BackendStatus::UnsupportedProfile,
                    detail: format!("backend `{}` does not implement audio decode", entry.name),
                    version: probe.version,
                }],
                guidance: availability_guidance(codec_id, CodecDirection::Decode, self.policy),
            })?;
        create(config, self.policy)
    }

    /// Opens a [`VideoEncoder`] using the deterministic priority order for `config.codec`.
    pub fn open_video_encoder(
        &self,
        config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoEncoder>, CodecError> {
        let codec_id = CodecId::Video(config.codec);
        let mut attempts = Vec::new();
        for &backend_id in video_selection_order(config.codec, CodecDirection::Encode, self.policy)
        {
            if let Some(entry) = find_backend(backend_id) {
                let probe = (entry.probe_video)(config.codec, CodecDirection::Encode, self.policy);
                if matches!(probe.status, BackendStatus::Available { .. })
                    && let Some(create) = entry.create_video_encoder
                {
                    return create(config, self.policy);
                }
                attempts.push(BackendAttempt {
                    backend: backend_id,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                });
            } else {
                attempts.push(unregistered_attempt(backend_id, self.policy));
            }
        }
        Err(CodecError::Unavailable {
            codec: codec_id,
            direction: CodecDirection::Encode,
            attempts,
            guidance: availability_guidance(codec_id, CodecDirection::Encode, self.policy),
        })
    }

    /// Opens an [`AudioEncoder`] using the deterministic priority order for `config.codec`.
    pub fn open_audio_encoder(
        &self,
        config: &AudioStreamConfig,
    ) -> Result<Box<dyn AudioEncoder>, CodecError> {
        let codec_id = CodecId::Audio(config.codec);
        let mut attempts = Vec::new();
        for &backend_id in audio_selection_order(config.codec, CodecDirection::Encode, self.policy)
        {
            if let Some(entry) = find_backend(backend_id) {
                let probe = (entry.probe_audio)(config.codec, CodecDirection::Encode, self.policy);
                if matches!(probe.status, BackendStatus::Available { .. })
                    && let Some(create) = entry.create_audio_encoder
                {
                    return create(config, self.policy);
                }
                attempts.push(BackendAttempt {
                    backend: backend_id,
                    status: probe.status,
                    detail: probe.detail,
                    version: probe.version,
                });
            } else {
                attempts.push(unregistered_attempt(backend_id, self.policy));
            }
        }
        Err(CodecError::Unavailable {
            codec: codec_id,
            direction: CodecDirection::Encode,
            attempts,
            guidance: availability_guidance(codec_id, CodecDirection::Encode, self.policy),
        })
    }
}

fn require_registered_backend(
    backend: CodecBackendId,
    codec: CodecId,
    direction: CodecDirection,
    policy: CodecPolicy,
) -> Result<&'static BackendEntry, CodecError> {
    find_backend(backend).ok_or_else(|| CodecError::Unavailable {
        codec,
        direction,
        attempts: vec![unregistered_attempt(backend, policy)],
        guidance: availability_guidance(codec, direction, policy),
    })
}

fn unregistered_attempt(backend: CodecBackendId, policy: CodecPolicy) -> BackendAttempt {
    if backend == CodecBackendId::OpenH264Cisco && !policy.allow_cisco_openh264 {
        return BackendAttempt {
            backend,
            status: BackendStatus::OptInNotInstalled,
            detail: "Cisco OpenH264 opt-in is disabled by policy".into(),
            version: None,
        };
    }
    BackendAttempt {
        backend,
        status: BackendStatus::MissingLibrary,
        detail: "backend not registered in this build".into(),
        version: None,
    }
}

/// Deterministic hardware-first selection order for video codecs (CODEC-design.md §2.4).
pub(crate) fn video_selection_order(
    codec: VideoCodec,
    direction: CodecDirection,
    policy: CodecPolicy,
) -> &'static [CodecBackendId] {
    match direction {
        CodecDirection::Decode => match codec {
            VideoCodec::H264 => {
                #[cfg(windows)]
                {
                    &[
                        CodecBackendId::MediaFoundation,
                        CodecBackendId::OpenH264Cisco,
                        CodecBackendId::FfmpegBundledLegacy,
                    ]
                }
                #[cfg(not(windows))]
                {
                    &[
                        CodecBackendId::Nvdec,
                        CodecBackendId::VaApi,
                        CodecBackendId::OpenH264Cisco,
                        CodecBackendId::FfmpegBundledLegacy,
                    ]
                }
            }
            VideoCodec::Hevc => {
                #[cfg(windows)]
                {
                    &[
                        CodecBackendId::MediaFoundation,
                        CodecBackendId::FfmpegBundledLegacy,
                    ]
                }
                #[cfg(not(windows))]
                {
                    &[
                        CodecBackendId::Nvdec,
                        CodecBackendId::VaApi,
                        CodecBackendId::FfmpegBundledLegacy,
                    ]
                }
            }
            VideoCodec::Av1 | VideoCodec::Vp9 => {
                if policy.force_software_ffmpeg {
                    &[CodecBackendId::FfmpegRoyaltyFree]
                } else {
                    #[cfg(windows)]
                    {
                        &[
                            CodecBackendId::MediaFoundation,
                            CodecBackendId::FfmpegRoyaltyFree,
                        ]
                    }
                    #[cfg(not(windows))]
                    {
                        &[
                            CodecBackendId::Nvdec,
                            CodecBackendId::VaApi,
                            CodecBackendId::FfmpegRoyaltyFree,
                        ]
                    }
                }
            }
            VideoCodec::Ffv1 | VideoCodec::Vp8 | VideoCodec::Mjpeg => {
                &[CodecBackendId::FfmpegRoyaltyFree]
            }
        },
        CodecDirection::Encode => match codec {
            VideoCodec::Av1
            | VideoCodec::Vp9
            | VideoCodec::Vp8
            | VideoCodec::Ffv1
            | VideoCodec::Mjpeg => &[CodecBackendId::FfmpegRoyaltyFree],
            VideoCodec::H264 => &[CodecBackendId::OpenH264Cisco],
            VideoCodec::Hevc => &[],
        },
    }
}

/// Deterministic selection order for audio codecs (CODEC-design.md §2.4).
pub(crate) fn audio_selection_order(
    codec: AudioCodec,
    direction: CodecDirection,
    _policy: CodecPolicy,
) -> &'static [CodecBackendId] {
    match direction {
        CodecDirection::Decode => match codec {
            AudioCodec::Opus
            | AudioCodec::Flac
            | AudioCodec::Vorbis
            | AudioCodec::PcmS16Le
            | AudioCodec::PcmF32Le => &[CodecBackendId::FfmpegRoyaltyFree],
            AudioCodec::Aac => {
                #[cfg(windows)]
                {
                    &[
                        CodecBackendId::MediaFoundation,
                        CodecBackendId::FfmpegBundledLegacy,
                    ]
                }
                #[cfg(not(windows))]
                {
                    &[CodecBackendId::FfmpegBundledLegacy]
                }
            }
        },
        CodecDirection::Encode => match codec {
            AudioCodec::Opus
            | AudioCodec::Flac
            | AudioCodec::Vorbis
            | AudioCodec::PcmS16Le
            | AudioCodec::PcmF32Le => &[CodecBackendId::FfmpegRoyaltyFree],
            AudioCodec::Aac => &[],
        },
    }
}

fn probe_video_capability(
    codec: VideoCodec,
    direction: CodecDirection,
    policy: CodecPolicy,
) -> CodecCapability {
    let mut attempts = Vec::new();
    let mut selected = None;
    for &backend_id in video_selection_order(codec, direction, policy) {
        let attempt = if let Some(entry) = find_backend(backend_id) {
            let probe = (entry.probe_video)(codec, direction, policy);
            if selected.is_none() && matches!(probe.status, BackendStatus::Available { .. }) {
                selected = Some(backend_id);
            }
            BackendAttempt {
                backend: backend_id,
                status: probe.status,
                detail: probe.detail,
                version: probe.version,
            }
        } else {
            unregistered_attempt(backend_id, policy)
        };
        attempts.push(attempt);
    }
    CodecCapability {
        codec: CodecId::Video(codec),
        direction,
        selected,
        attempts,
    }
}

fn probe_audio_capability(
    codec: AudioCodec,
    direction: CodecDirection,
    policy: CodecPolicy,
) -> CodecCapability {
    let mut attempts = Vec::new();
    let mut selected = None;
    for &backend_id in audio_selection_order(codec, direction, policy) {
        let attempt = if let Some(entry) = find_backend(backend_id) {
            let probe = (entry.probe_audio)(codec, direction, policy);
            if selected.is_none() && matches!(probe.status, BackendStatus::Available { .. }) {
                selected = Some(backend_id);
            }
            BackendAttempt {
                backend: backend_id,
                status: probe.status,
                detail: probe.detail,
                version: probe.version,
            }
        } else {
            unregistered_attempt(backend_id, policy)
        };
        attempts.push(attempt);
    }
    CodecCapability {
        codec: CodecId::Audio(codec),
        direction,
        selected,
        attempts,
    }
}

fn availability_guidance(codec: CodecId, direction: CodecDirection, policy: CodecPolicy) -> String {
    match (codec, direction) {
        (CodecId::Video(VideoCodec::H264), CodecDirection::Decode) => {
            if policy.allow_cisco_openh264 {
                "Install/enable GPU video decode drivers (NVIDIA NVDEC or VA-API on Linux; Windows Media Foundation on Windows), install the verified Cisco OpenH264 binary, or transcode to royalty-free AV1/VP9/FFV1.".into()
            } else {
                "Install/enable GPU video decode drivers (NVIDIA NVDEC or VA-API on Linux; Windows Media Foundation on Windows), opt in to Cisco OpenH264 if enabled, or transcode to royalty-free AV1/VP9/FFV1.".into()
            }
        }
        (CodecId::Video(VideoCodec::Hevc), CodecDirection::Decode) => {
            "HEVC decode requires GPU/OS hardware support (NVDEC on Linux; Windows Media Foundation HEVC Video Extension on Windows) or transcoding to royalty-free AV1/VP9/FFV1.".into()
        }
        (CodecId::Audio(AudioCodec::Aac), CodecDirection::Decode) => {
            "AAC decode requires Windows Media Foundation on Windows; on Linux transcode audio to royalty-free Opus, FLAC, or WAV/PCM.".into()
        }
        (CodecId::Video(VideoCodec::H264 | VideoCodec::Hevc), CodecDirection::Encode)
        | (CodecId::Audio(AudioCodec::Aac), CodecDirection::Encode) => {
            "Patent-encumbered encoding is disabled in Broadsword's bundled SDK; use royalty-free AV1/VP9/FFV1 video and Opus/FLAC/PCM audio.".into()
        }
        (CodecId::Video(VideoCodec::Av1), CodecDirection::Decode) => {
            "Software AV1 decode requires staged `libdav1d` in the LGPL FFmpeg SDK (or GPU AV1 decode via NVDEC/Media Foundation).".into()
        }
        _ => {
            "Verify the staged LGPL FFmpeg SDK (`NativeLib::Ffmpeg`) includes the required royalty-free codec library.".into()
        }
    }
}
