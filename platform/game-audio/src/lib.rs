//! Real-time 3D game audio engine (`platform/game-audio`).
//!
//! Provides:
//! - Safe decoding of WAV (pure Rust via `mediaio::wav`) and FLAC / Ogg Vorbis / Ogg Opus
//!   (via `mediaio::pipeline::AudioStreamReader` backed by dynamically linked LGPL-2.1+ FFmpeg 9.1),
//!   with hard limits on file size, decoded memory, duration, sample rate, and channels.
//! - Background worker-thread disk streaming for long music/ambience tracks into lock-free rings.
//! - Lock-free, zero-allocation, zero-deallocation real-time mixer (`>= 128` real voices + pre-allocated
//!   virtual voice pool), priorities, voice stealing with declick tails, bounded concurrency groups,
//!   sample-accurate start, seamless loop wrapping, polyphase Kaiser-windowed sinc resampling with
//!   AVX2+FMA and portable scalar fallback, and click-free gain/mute/stop transitions.
//! - Acyclic named submix graph (`MAX_SUBMIXES = 32`, defaulting to `Master`, `Music`, `Effects`,
//!   `Voice`, `Interface`) with auxiliary sends, per-bus zero-alloc effect chains (LPF/HPF/BPF/EQ/
//!   Compressor/StereoDelay/Gain), shared 8-line Hadamard FDN reverb send, side-chain ducking of
//!   `Music` under `Voice`, and a multichannel lookahead brick-wall limiter on `Master`.
//! - 3D spatialization: listener/sources, Inverse/Linear/CustomCurve distance models, sound cones,
//!   classical Doppler pitch shift, constant-power Stereo / 5.1 / 7.1 panning, and hooks for
//!   occlusion and environmental reverb zones.
//! - Gameplay features: deterministic randomized sound cues, sample-locked layered interactive
//!   music, and sample-accurate timeline marker reporting.
//! - Bit-exact deterministic offline render mode plus live Linux/Windows SDL3 output via
//!   `platform/audio-device`.

pub mod command;
pub mod concurrency;
pub mod convolver;
pub mod cue;
pub mod decode;
pub mod effects;
pub mod engine;
pub mod error;
pub mod events;
pub mod hrtf;
pub mod limits;
pub mod mixer;
pub mod music;
pub mod output;
pub mod queue;
pub mod resampler;
pub mod spatial;
pub mod stream;
pub mod submix;
pub mod voice;

pub use command::{AudioEvent, Command, RetiredResource};
pub use concurrency::{
    ConcurrencyGroupConfig, ConcurrencyGroupId, ConcurrencyRule, MAX_CONCURRENCY_GROUPS,
};
pub use convolver::{
    CONVOLVER_BLOCK_FRAMES, ConvolutionReverbConfig, DEFAULT_MAX_CONVOLVER_FRAMES,
    DualZoneConvolver, PartitionedConvolver, PreparedIr,
};
pub use cue::{DeterministicRng, ResolvedCue, SoundCue, SoundVariation};
pub use decode::{
    AudioFileFormat, MAX_MARKERS_PER_CLIP, MarkerDef, SoundData, load_file, load_wav_bytes,
};
pub use effects::{
    BusId, DuckingConfig, FdnReverb, HdrConfig, HdrWindow, LfoWaveform, LimiterConfig,
    LookaheadLimiter, ReverbParams, SidechainDucker, VoiceEnvelope, VoiceLfo, VoiceModConfig,
    VoiceModTarget, db_to_linear, linear_to_db,
};
pub use engine::{AudioEngine, EngineConfig};
pub use error::AudioError;
pub use events::{
    AssetRequirement, ClipRef, ContainerNode, EVENT_FORMAT_VERSION, EventAsset, EventBank,
    EventDef, EventInstanceId, EventParseError, EventParseLimits, EventPlayOptions, EventSystem,
    LayerNode, NamedConcurrencyGroup, ParamBinding, ParamCurve, ParamDef, ParamTarget,
};
pub use hrtf::{HRTF_TAPS, HrtfDataset, HrtfEntry};
pub use limits::AudioLimits;
pub use mixer::{
    DEFAULT_MAX_VIRTUAL_VOICES, DEFAULT_VIRTUALIZE_THRESHOLD, MIN_VOICES, Mixer, MixerConfig,
};
pub use music::{
    BridgeSegment, InteractiveMusic, MusicLayer, MusicPlaylist, MusicSegment, MusicSegmentLayer,
    MusicSystem, PlaylistMode, SyncPoint, TimeSignature, TransitionMode, TransitionRule,
};
pub use output::LiveOutput;
pub use queue::{QueueConsumer, QueueProducer, spsc_queue};
pub use resampler::{LoopRegion, SincTable};
pub use spatial::{
    DistanceModel, DopplerConfig, Listener, ListenerOutputMode, MAX_CURVE_POINTS,
    MAX_OUTPUT_CHANNELS, OcclusionQuery, OcclusionResult, ReverbZone, ReverbZoneManager, SoundCone,
    Source3D, SpatialResult, SpeakerLayout, ZoneBounds, compute_doppler_ratio, compute_pan_gains,
    evaluate_spatial,
};
pub use stream::{StreamVoiceSource, StreamWorker};
pub use submix::{
    BusEffectSpec, MAX_EFFECTS_PER_BUS, MAX_SENDS_PER_BUS, MAX_SUBMIXES, SubmixGraphDesc,
    SubmixSend, SubmixSpec,
};
pub use voice::{MarkerPoint, PlayParams, StealPolicy, VirtualizeMode, VoiceId, VoicePriority};
