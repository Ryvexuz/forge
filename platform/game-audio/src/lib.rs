//! Real-time 3D game audio engine (`platform/game-audio`).
//!
//! Provides:
//! - Safe decoding of WAV (pure Rust via `mediaio::wav`) and FLAC / Ogg Vorbis / Ogg Opus
//!   (via `mediaio::pipeline::AudioStreamReader` backed by dynamically linked LGPL-2.1+ FFmpeg 9.1),
//!   with hard limits on file size, decoded memory, duration, sample rate, and channels.
//! - Background worker-thread disk streaming for long music/ambience tracks into lock-free rings.
//! - Lock-free, zero-allocation, zero-deallocation real-time mixer (`>= 128` voices), priorities,
//!   voice stealing with declick tails, sample-accurate start, seamless loop wrapping, Kaiser-windowed
//!   sinc resampling with anti-aliasing, and click-free gain/mute/stop transitions.
//! - Five mixing buses (`Master`, `Music`, `Effects`, `Voice`, `Interface`) with volume, mute,
//!   low-pass filter, shared 8-line Hadamard FDN reverb send, side-chain ducking of `Music` under
//!   `Voice`, and a multichannel lookahead brick-wall limiter on `Master`.
//! - 3D spatialization: listener/sources, Inverse/Linear/CustomCurve distance models, sound cones,
//!   classical Doppler pitch shift, constant-power Stereo / 5.1 / 7.1 panning, and hooks for
//!   occlusion and environmental reverb zones. (Measured HRTF binaural panning is omitted because
//!   no freely licensed measured HRTF dataset is bundled with the workspace.)
//! - Gameplay features: deterministic randomized sound cues, sample-locked layered interactive
//!   music, and sample-accurate timeline marker reporting.
//! - Bit-exact deterministic offline render mode plus live Linux output via `platform/audio-device`.

pub mod command;
pub mod cue;
pub mod decode;
pub mod effects;
pub mod engine;
pub mod error;
pub mod limits;
pub mod mixer;
pub mod music;
pub mod output;
pub mod queue;
pub mod resampler;
pub mod spatial;
pub mod stream;
pub mod voice;

pub use command::{AudioEvent, Command, RetiredResource};
pub use cue::{DeterministicRng, ResolvedCue, SoundCue, SoundVariation};
pub use decode::{
    AudioFileFormat, MAX_MARKERS_PER_CLIP, MarkerDef, SoundData, load_file, load_wav_bytes,
};
pub use effects::{
    BusId, DuckingConfig, FdnReverb, LimiterConfig, LookaheadLimiter, ReverbParams,
    SidechainDucker, db_to_linear, linear_to_db,
};
pub use engine::{AudioEngine, EngineConfig};
pub use error::AudioError;
pub use limits::AudioLimits;
pub use mixer::{MIN_VOICES, Mixer, MixerConfig};
pub use music::{InteractiveMusic, MusicLayer};
pub use output::LiveOutput;
pub use queue::{QueueConsumer, QueueProducer, spsc_queue};
pub use resampler::{LoopRegion, SincTable};
pub use spatial::{
    DistanceModel, DopplerConfig, Listener, MAX_CURVE_POINTS, MAX_OUTPUT_CHANNELS, OcclusionQuery,
    OcclusionResult, ReverbZone, ReverbZoneManager, SoundCone, Source3D, SpatialResult,
    SpeakerLayout, ZoneBounds, compute_doppler_ratio, compute_pan_gains, evaluate_spatial,
};
pub use stream::{StreamVoiceSource, StreamWorker};
pub use voice::{MarkerPoint, PlayParams, StealPolicy, VoiceId, VoicePriority};
