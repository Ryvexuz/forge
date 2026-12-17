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
    /// When set, the only backend this registry may probe, open or retry; every other backend
    /// is reported as [`BackendStatus::DisabledByPolicy`] without being consulted.
    only_backend: Option<CodecBackendId>,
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
            only_backend: None,
        }
    }

    /// Builds an isolated registry that consults only the registered `FfmpegRoyaltyFree`
    /// backend (CPU-only LGPL FFmpeg).
    ///
    /// No other backend is probed, opened or retried, so building or using this registry never
    /// loads GPU driver libraries or opens GPU device nodes. Excluded backends, including
    /// explicit pins such as VA-API or the legacy FFmpeg build, are reported as
    /// [`BackendStatus::DisabledByPolicy`]. H.264, HEVC and AAC decode are therefore unavailable.
    /// The process-wide [`CodecRegistry::global`] and [`CodecRegistry::probe_with`] are unchanged.
    #[must_use]
    pub fn royalty_free_only() -> Self {
        let policy = CodecPolicy {
            force_software_ffmpeg: true,
            allow_cisco_openh264: false,
        };
        let only = CodecBackendId::FfmpegRoyaltyFree;
        let mut capabilities = Vec::new();
        for codec in VideoCodec::ALL {
            for direction in [CodecDirection::Decode, CodecDirection::Encode] {
                capabilities.push(probe_video_capability_filtered(
                    codec,
                    direction,
                    policy,
                    Some(only),
                ));
            }
        }
        for codec in AudioCodec::ALL {
            for direction in [CodecDirection::Decode, CodecDirection::Encode] {
                capabilities.push(probe_audio_capability_filtered(
                    codec,
                    direction,
                    policy,
                    Some(only),
                ));
            }
        }
        Self {
            policy,
            capabilities,
            only_backend: Some(only),
        }
    }

    /// The single backend this registry is restricted to, or `None` for the full
    /// hardware-first order.
    #[must_use]
    pub const fn restricted_to(&self) -> Option<CodecBackendId> {
        self.only_backend
    }

    fn admits(&self, backend: CodecBackendId) -> bool {
        self.only_backend.is_none_or(|only| only == backend)
    }

    fn reject_excluded(
        &self,
        backend: CodecBackendId,
        codec: CodecId,
        direction: CodecDirection,
    ) -> Result<(), CodecError> {
        if self.admits(backend) {
            return Ok(());
        }
        Err(CodecError::Unavailable {
            codec,
            direction,
            attempts: vec![excluded_attempt(backend)],
            guidance: availability_guidance(codec, direction, self.policy),
        })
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
            if !self.admits(backend_id) {
                attempts.push(excluded_attempt(backend_id));
                continue;
            }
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
        self.reject_excluded(backend, codec_id, CodecDirection::Decode)?;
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
            if !self.admits(backend_id) {
                attempts.push(excluded_attempt(backend_id));
                continue;
            }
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
        self.reject_excluded(backend, codec_id, CodecDirection::Decode)?;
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
        let order = video_selection_order(config.codec, CodecDirection::Encode, self.policy);
        open_video_encoder_filtered(config, self.policy, order, find_backend, |id| {
            self.admits(id)
        })
    }

    /// Opens an [`AudioEncoder`] using the deterministic priority order for `config.codec`.
    pub fn open_audio_encoder(
        &self,
        config: &AudioStreamConfig,
    ) -> Result<Box<dyn AudioEncoder>, CodecError> {
        let order = audio_selection_order(config.codec, CodecDirection::Encode, self.policy);
        open_audio_encoder_filtered(config, self.policy, order, find_backend, |id| {
            self.admits(id)
        })
    }
}

#[cfg(test)]
fn open_video_encoder_with_lookup(
    config: &VideoStreamConfig,
    policy: CodecPolicy,
    order: &[CodecBackendId],
    lookup: impl Fn(CodecBackendId) -> Option<&'static BackendEntry>,
) -> Result<Box<dyn VideoEncoder>, CodecError> {
    open_video_encoder_filtered(config, policy, order, lookup, |_| true)
}

fn open_video_encoder_filtered(
    config: &VideoStreamConfig,
    policy: CodecPolicy,
    order: &[CodecBackendId],
    lookup: impl Fn(CodecBackendId) -> Option<&'static BackendEntry>,
    admits: impl Fn(CodecBackendId) -> bool,
) -> Result<Box<dyn VideoEncoder>, CodecError> {
    let codec_id = CodecId::Video(config.codec);
    let mut attempts = Vec::new();
    for &backend_id in order {
        if !admits(backend_id) {
            attempts.push(excluded_attempt(backend_id));
            continue;
        }
        if let Some(entry) = lookup(backend_id) {
            let probe = (entry.probe_video)(config.codec, CodecDirection::Encode, policy);
            if matches!(probe.status, BackendStatus::Available { .. })
                && let Some(create) = entry.create_video_encoder
            {
                match create(config, policy) {
                    Ok(enc) => return Ok(enc),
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
            attempts.push(unregistered_attempt(backend_id, policy));
        }
    }
    Err(CodecError::Unavailable {
        codec: codec_id,
        direction: CodecDirection::Encode,
        attempts,
        guidance: availability_guidance(codec_id, CodecDirection::Encode, policy),
    })
}

#[cfg(test)]
fn open_audio_encoder_with_lookup(
    config: &AudioStreamConfig,
    policy: CodecPolicy,
    order: &[CodecBackendId],
    lookup: impl Fn(CodecBackendId) -> Option<&'static BackendEntry>,
) -> Result<Box<dyn AudioEncoder>, CodecError> {
    open_audio_encoder_filtered(config, policy, order, lookup, |_| true)
}

fn open_audio_encoder_filtered(
    config: &AudioStreamConfig,
    policy: CodecPolicy,
    order: &[CodecBackendId],
    lookup: impl Fn(CodecBackendId) -> Option<&'static BackendEntry>,
    admits: impl Fn(CodecBackendId) -> bool,
) -> Result<Box<dyn AudioEncoder>, CodecError> {
    let codec_id = CodecId::Audio(config.codec);
    let mut attempts = Vec::new();
    for &backend_id in order {
        if !admits(backend_id) {
            attempts.push(excluded_attempt(backend_id));
            continue;
        }
        if let Some(entry) = lookup(backend_id) {
            let probe = (entry.probe_audio)(config.codec, CodecDirection::Encode, policy);
            if matches!(probe.status, BackendStatus::Available { .. })
                && let Some(create) = entry.create_audio_encoder
            {
                match create(config, policy) {
                    Ok(enc) => return Ok(enc),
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
            attempts.push(unregistered_attempt(backend_id, policy));
        }
    }
    Err(CodecError::Unavailable {
        codec: codec_id,
        direction: CodecDirection::Encode,
        attempts,
        guidance: availability_guidance(codec_id, CodecDirection::Encode, policy),
    })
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

fn excluded_attempt(backend: CodecBackendId) -> BackendAttempt {
    BackendAttempt {
        backend,
        status: BackendStatus::DisabledByPolicy,
        detail: "excluded by the royalty-free-only registry (not probed)".into(),
        version: None,
    }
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
    probe_video_capability_filtered(codec, direction, policy, None)
}

fn probe_video_capability_filtered(
    codec: VideoCodec,
    direction: CodecDirection,
    policy: CodecPolicy,
    only: Option<CodecBackendId>,
) -> CodecCapability {
    let mut attempts = Vec::new();
    let mut selected = None;
    for &backend_id in video_selection_order(codec, direction, policy) {
        let attempt = if only.is_some_and(|o| o != backend_id) {
            excluded_attempt(backend_id)
        } else if let Some(entry) = find_backend(backend_id) {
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
    probe_audio_capability_filtered(codec, direction, policy, None)
}

fn probe_audio_capability_filtered(
    codec: AudioCodec,
    direction: CodecDirection,
    policy: CodecPolicy,
    only: Option<CodecBackendId>,
) -> CodecCapability {
    let mut attempts = Vec::new();
    let mut selected = None;
    for &backend_id in audio_selection_order(codec, direction, policy) {
        let attempt = if only.is_some_and(|o| o != backend_id) {
            excluded_attempt(backend_id)
        } else if let Some(entry) = find_backend(backend_id) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{AudioBuffer, AudioSampleFormat};
    use crate::codec::types::{BackendProbe, PacketMeta};
    use crate::video::VideoFrame;

    struct DummyVideoEncoder(CodecBackendId);
    impl VideoEncoder for DummyVideoEncoder {
        fn backend(&self) -> CodecBackendId {
            self.0
        }
        fn push_frame(&mut self, _frame: &VideoFrame) -> Result<(), CodecError> {
            Ok(())
        }
        fn pull_packet(&mut self, _out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError> {
            Ok(None)
        }
        fn finish(&mut self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    struct DummyAudioEncoder(CodecBackendId);
    impl AudioEncoder for DummyAudioEncoder {
        fn backend(&self) -> CodecBackendId {
            self.0
        }
        fn push_audio(&mut self, _buf: &AudioBuffer) -> Result<(), CodecError> {
            Ok(())
        }
        fn pull_packet(&mut self, _out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError> {
            Ok(None)
        }
        fn finish(&mut self) -> Result<(), CodecError> {
            Ok(())
        }
    }

    fn probe_video_ok(_: VideoCodec, _: CodecDirection, _: CodecPolicy) -> BackendProbe {
        BackendProbe::available(false, "1.0", "test video encoder")
    }

    fn probe_audio_ok(_: AudioCodec, _: CodecDirection, _: CodecPolicy) -> BackendProbe {
        BackendProbe::available(false, "1.0", "test audio encoder")
    }

    fn fail_video_open(
        _: &VideoStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn VideoEncoder>, CodecError> {
        Err(CodecError::UnsupportedProfile(
            "primary video profile unsupported".into(),
        ))
    }

    fn fail_video_limits(
        _: &VideoStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn VideoEncoder>, CodecError> {
        Err(CodecError::LimitsExceeded(
            "video dimensions exceed limit".into(),
        ))
    }

    fn succeed_video_open(
        _: &VideoStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn VideoEncoder>, CodecError> {
        Ok(Box::new(DummyVideoEncoder(
            CodecBackendId::FfmpegRoyaltyFree,
        )))
    }

    fn fail_audio_open(
        _: &AudioStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn AudioEncoder>, CodecError> {
        Err(CodecError::BackendFailed {
            backend: CodecBackendId::MediaFoundation,
            detail: "primary audio encoder init failed".into(),
        })
    }

    fn fail_audio_limits(
        _: &AudioStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn AudioEncoder>, CodecError> {
        Err(CodecError::LimitsExceeded(
            "audio channels exceed limit".into(),
        ))
    }

    fn succeed_audio_open(
        _: &AudioStreamConfig,
        _: CodecPolicy,
    ) -> Result<Box<dyn AudioEncoder>, CodecError> {
        Ok(Box::new(DummyAudioEncoder(
            CodecBackendId::FfmpegRoyaltyFree,
        )))
    }

    static FAILING_VIDEO_PRIMARY: BackendEntry = BackendEntry {
        id: CodecBackendId::OpenH264Cisco,
        name: "failing-video-primary",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: Some(fail_video_open),
        create_audio_encoder: None,
    };

    static LIMITS_VIDEO_PRIMARY: BackendEntry = BackendEntry {
        id: CodecBackendId::Nvdec,
        name: "limits-video-primary",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: Some(fail_video_limits),
        create_audio_encoder: None,
    };

    static WORKING_VIDEO_FALLBACK: BackendEntry = BackendEntry {
        id: CodecBackendId::FfmpegRoyaltyFree,
        name: "working-video-fallback",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: Some(succeed_video_open),
        create_audio_encoder: None,
    };

    static FAILING_AUDIO_PRIMARY: BackendEntry = BackendEntry {
        id: CodecBackendId::MediaFoundation,
        name: "failing-audio-primary",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: None,
        create_audio_encoder: Some(fail_audio_open),
    };

    static LIMITS_AUDIO_PRIMARY: BackendEntry = BackendEntry {
        id: CodecBackendId::VaApi,
        name: "limits-audio-primary",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: None,
        create_audio_encoder: Some(fail_audio_limits),
    };

    static WORKING_AUDIO_FALLBACK: BackendEntry = BackendEntry {
        id: CodecBackendId::FfmpegRoyaltyFree,
        name: "working-audio-fallback",
        probe_video: probe_video_ok,
        probe_audio: probe_audio_ok,
        create_video_decoder: None,
        create_audio_decoder: None,
        create_video_encoder: None,
        create_audio_encoder: Some(succeed_audio_open),
    };

    #[test]
    fn video_encoder_open_failure_records_attempt_and_tries_next_backend() {
        let cfg = VideoStreamConfig::encode(VideoCodec::Vp9, 320, 180, 30);
        let policy = CodecPolicy::default();

        // 1. Primary fails open -> falls through to next backend and succeeds.
        let enc = open_video_encoder_with_lookup(
            &cfg,
            policy,
            &[
                CodecBackendId::OpenH264Cisco,
                CodecBackendId::FfmpegRoyaltyFree,
            ],
            |id| match id {
                CodecBackendId::OpenH264Cisco => Some(&FAILING_VIDEO_PRIMARY),
                CodecBackendId::FfmpegRoyaltyFree => Some(&WORKING_VIDEO_FALLBACK),
                _ => None,
            },
        )
        .expect("video encoder must fall back to next backend after primary open failure");
        assert_eq!(enc.backend(), CodecBackendId::FfmpegRoyaltyFree);

        // 2. All backends fail open -> returns Unavailable recording each failed attempt.
        let err = open_video_encoder_with_lookup(
            &cfg,
            policy,
            &[CodecBackendId::OpenH264Cisco, CodecBackendId::VaApi],
            |id| match id {
                CodecBackendId::OpenH264Cisco => Some(&FAILING_VIDEO_PRIMARY),
                _ => None,
            },
        )
        .err()
        .expect("all failing video encoder backends must return Unavailable");
        match err {
            CodecError::Unavailable {
                direction,
                attempts,
                ..
            } => {
                assert_eq!(direction, CodecDirection::Encode);
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0].backend, CodecBackendId::OpenH264Cisco);
                assert_eq!(attempts[0].status, BackendStatus::UnsupportedProfile);
                assert!(
                    attempts[0].detail.contains("open failed:")
                        && attempts[0]
                            .detail
                            .contains("primary video profile unsupported"),
                    "unexpected attempt detail: {}",
                    attempts[0].detail
                );
                assert_eq!(attempts[1].backend, CodecBackendId::VaApi);
                assert_eq!(attempts[1].status, BackendStatus::MissingLibrary);
            }
            other => panic!("expected CodecError::Unavailable, got {other:?}"),
        }

        // 3. LimitsExceeded propagates immediately without falling back.
        let limits_err = open_video_encoder_with_lookup(
            &cfg,
            policy,
            &[CodecBackendId::Nvdec, CodecBackendId::FfmpegRoyaltyFree],
            |id| match id {
                CodecBackendId::Nvdec => Some(&LIMITS_VIDEO_PRIMARY),
                CodecBackendId::FfmpegRoyaltyFree => Some(&WORKING_VIDEO_FALLBACK),
                _ => None,
            },
        )
        .err()
        .expect("LimitsExceeded must propagate immediately");
        assert!(
            matches!(limits_err, CodecError::LimitsExceeded(ref m) if m.contains("video dimensions exceed limit")),
            "expected LimitsExceeded, got {limits_err:?}"
        );
    }

    #[test]
    fn audio_encoder_open_failure_records_attempt_and_tries_next_backend() {
        let cfg = AudioStreamConfig::encode(AudioCodec::Flac, 48_000, 2, AudioSampleFormat::I16);
        let policy = CodecPolicy::default();

        // 1. Primary fails open -> falls through to next backend and succeeds.
        let enc = open_audio_encoder_with_lookup(
            &cfg,
            policy,
            &[
                CodecBackendId::MediaFoundation,
                CodecBackendId::FfmpegRoyaltyFree,
            ],
            |id| match id {
                CodecBackendId::MediaFoundation => Some(&FAILING_AUDIO_PRIMARY),
                CodecBackendId::FfmpegRoyaltyFree => Some(&WORKING_AUDIO_FALLBACK),
                _ => None,
            },
        )
        .expect("audio encoder must fall back to next backend after primary open failure");
        assert_eq!(enc.backend(), CodecBackendId::FfmpegRoyaltyFree);

        // 2. All backends fail open -> returns Unavailable recording each failed attempt.
        let err = open_audio_encoder_with_lookup(
            &cfg,
            policy,
            &[CodecBackendId::MediaFoundation, CodecBackendId::VaApi],
            |id| match id {
                CodecBackendId::MediaFoundation => Some(&FAILING_AUDIO_PRIMARY),
                _ => None,
            },
        )
        .err()
        .expect("all failing audio encoder backends must return Unavailable");
        match err {
            CodecError::Unavailable {
                direction,
                attempts,
                ..
            } => {
                assert_eq!(direction, CodecDirection::Encode);
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0].backend, CodecBackendId::MediaFoundation);
                assert_eq!(attempts[0].status, BackendStatus::UnsupportedProfile);
                assert!(
                    attempts[0].detail.contains("open failed:")
                        && attempts[0]
                            .detail
                            .contains("primary audio encoder init failed"),
                    "unexpected attempt detail: {}",
                    attempts[0].detail
                );
                assert_eq!(attempts[1].backend, CodecBackendId::VaApi);
                assert_eq!(attempts[1].status, BackendStatus::MissingLibrary);
            }
            other => panic!("expected CodecError::Unavailable, got {other:?}"),
        }

        // 3. LimitsExceeded propagates immediately without falling back.
        let limits_err = open_audio_encoder_with_lookup(
            &cfg,
            policy,
            &[CodecBackendId::VaApi, CodecBackendId::FfmpegRoyaltyFree],
            |id| match id {
                CodecBackendId::VaApi => Some(&LIMITS_AUDIO_PRIMARY),
                CodecBackendId::FfmpegRoyaltyFree => Some(&WORKING_AUDIO_FALLBACK),
                _ => None,
            },
        )
        .err()
        .expect("LimitsExceeded must propagate immediately");
        assert!(
            matches!(limits_err, CodecError::LimitsExceeded(ref m) if m.contains("audio channels exceed limit")),
            "expected LimitsExceeded, got {limits_err:?}"
        );
    }
}
