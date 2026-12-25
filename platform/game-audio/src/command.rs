//! Lock-free command, event, and resource-retirement messages exchanged between the game thread
//! and the real-time audio mixer.

use std::sync::Arc;

use crate::decode::SoundData;
use crate::effects::{BusId, DuckingConfig, LimiterConfig, ReverbParams};
use crate::spatial::{DopplerConfig, Listener, OcclusionResult, Source3D};
use crate::stream::StreamVoiceSource;
use crate::voice::{PlayParams, VoiceId};

/// Commands sent from the game/control thread to the real-time audio mixer via a lock-free queue.
pub enum Command {
    /// Start playing an in-memory decoded sound clip.
    PlayMemory {
        params: PlayParams,
        data: Arc<SoundData>,
    },
    /// Start playing a disk-streamed audio source.
    PlayStream {
        params: PlayParams,
        stream: Box<StreamVoiceSource>,
    },
    /// Smoothly stop a playing voice (`fade_frames == None` uses default click-free fade).
    StopVoice {
        voice_id: VoiceId,
        fade_frames: Option<u32>,
    },
    /// Smoothly stop all active voices.
    StopAll { fade_frames: Option<u32> },
    /// Update a playing voice's linear gain smoothly.
    SetVoiceGain {
        voice_id: VoiceId,
        gain: f32,
        fade_frames: Option<u32>,
    },
    /// Update a playing voice's playback pitch multiplier.
    SetVoicePitch { voice_id: VoiceId, pitch: f32 },
    /// Update a playing voice's 3D spatial source pose/parameters.
    SetVoiceSpatial {
        voice_id: VoiceId,
        spatial: Source3D,
    },
    /// Update a playing voice's acoustic occlusion state.
    SetVoiceOcclusion {
        voice_id: VoiceId,
        occlusion: OcclusionResult,
    },
    /// Update a playing voice's wet reverb send level.
    SetVoiceReverbSend { voice_id: VoiceId, send: f32 },
    /// Update the 3D listener pose and velocity.
    SetListener(Listener),
    /// Update global Doppler configuration.
    SetDoppler(DopplerConfig),
    /// Smoothly update a bus's linear volume.
    SetBusVolume {
        bus: BusId,
        volume: f32,
        fade_frames: Option<u32>,
    },
    /// Smoothly mute or unmute a bus.
    SetBusMute {
        bus: BusId,
        muted: bool,
        fade_frames: Option<u32>,
    },
    /// Smoothly enable, sweep, or bypass a bus low-pass filter.
    SetBusLowPass { bus: BusId, cutoff_hz: Option<f32> },
    /// Smoothly update a bus's wet reverb send level.
    SetBusReverbSend { bus: BusId, send: f32 },
    /// Update Music-under-Voice side-chain ducking parameters.
    SetDucking(DuckingConfig),
    /// Update shared algorithmic reverb parameters (e.g. from Reverb Zones).
    SetReverbParams(ReverbParams),
    /// Update master brick-wall limiter parameters.
    SetLimiter(LimiterConfig),
}

/// Owned audio resources handed back from the audio thread to the game thread for deallocation.
///
/// The audio thread NEVER drops an `Arc<SoundData>` or `Box<StreamVoiceSource>` directly;
/// instead it moves them into the lock-free retirement queue so `dealloc` runs off the RT thread.
pub enum RetiredResource {
    Memory(Arc<SoundData>),
    Stream(Box<StreamVoiceSource>),
}

/// Real-time telemetry and gameplay events emitted lock-free by the mixer (`Copy`, zero alloc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioEvent {
    /// A voice crossed a timeline marker at exact `mixer_frame`.
    MarkerPassed {
        voice_id: VoiceId,
        marker_id: u32,
        mixer_frame: u64,
    },
    /// A voice finished playing or completed its stop fade-out.
    VoiceFinished { voice_id: VoiceId, mixer_frame: u64 },
    /// A voice was stolen to make room for a newer voice.
    VoiceStolen {
        voice_id: VoiceId,
        by_voice_id: VoiceId,
        mixer_frame: u64,
    },
    /// A play command could not start because all voices had strictly higher priority.
    VoiceRejected { voice_id: VoiceId, mixer_frame: u64 },
}
