//! Lock-free command, event, and resource-retirement messages exchanged between the game thread
//! and the real-time audio mixer.

use std::sync::Arc;

use crate::concurrency::{ConcurrencyGroupConfig, ConcurrencyGroupId};
use crate::convolver::PreparedIr;
use crate::decode::SoundData;
use crate::effects::{
    BusId, DuckingConfig, HdrConfig, LimiterConfig, ReverbParams, VoiceModConfig,
};
use crate::spatial::{DopplerConfig, Listener, OcclusionResult, Source3D};
use crate::stream::StreamVoiceSource;
use crate::submix::BusEffectSpec;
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
    /// Smoothly stop a playing or virtualized voice (`fade_frames == None` uses default fade).
    StopVoice {
        voice_id: VoiceId,
        fade_frames: Option<u32>,
    },
    /// Schedule a sample-accurate stop at `stop_frame` (`fade_frames == Some(0)` = hard cut).
    StopVoiceAt {
        voice_id: VoiceId,
        stop_frame: u64,
        fade_frames: Option<u32>,
    },
    /// Smoothly stop all active and virtualized voices.
    StopAll { fade_frames: Option<u32> },
    /// Update a playing or virtualized voice's linear gain smoothly.
    SetVoiceGain {
        voice_id: VoiceId,
        gain: f32,
        fade_frames: Option<u32>,
    },
    /// Update a playing or virtualized voice's playback pitch multiplier.
    SetVoicePitch { voice_id: VoiceId, pitch: f32 },
    /// Update a playing or virtualized voice's 3D spatial source pose/parameters.
    SetVoiceSpatial {
        voice_id: VoiceId,
        spatial: Source3D,
    },
    /// Update a playing or virtualized voice's acoustic occlusion state.
    SetVoiceOcclusion {
        voice_id: VoiceId,
        occlusion: OcclusionResult,
    },
    /// Update a playing or virtualized voice's user low-pass cutoff frequency in Hz.
    SetVoiceLowPass {
        voice_id: VoiceId,
        cutoff_hz: Option<f32>,
    },
    /// Update a playing or virtualized voice's per-voice LFO / ADSR modulation config.
    SetVoiceModulation {
        voice_id: VoiceId,
        modulation: VoiceModConfig,
    },
    /// Update a playing or virtualized voice's wet reverb send level.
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
    /// Update one insert effect slot on a submix bus (zero-alloc on RT thread).
    SetBusEffect {
        bus: BusId,
        slot: usize,
        effect: BusEffectSpec,
    },
    /// Smoothly update an existing auxiliary send gain between two submix buses.
    SetBusSend { from: BusId, to: BusId, gain: f32 },
    /// Configure or update a bounded concurrency group.
    SetConcurrencyGroup {
        group: ConcurrencyGroupId,
        config: ConcurrencyGroupConfig,
    },
    /// Remove limits on a concurrency group.
    ClearConcurrencyGroup { group: ConcurrencyGroupId },
    /// Update Music-under-Voice side-chain ducking parameters.
    SetDucking(DuckingConfig),
    /// Update HDR loudness window configuration.
    SetHdrConfig(HdrConfig),
    /// Update shared algorithmic reverb parameters (e.g. from Reverb Zones).
    SetReverbParams(ReverbParams),
    /// Transition the dual-zone partitioned convolution reverb smoothly to a new zone IR.
    SetConvolutionIr {
        ir: Option<Arc<PreparedIr>>,
        blend_frames: Option<u32>,
    },
    /// Assign a prepared IR directly to convolution zone slot `0` (A) or `1` (B).
    SetConvolutionSlotIr {
        slot: usize,
        ir: Option<Arc<PreparedIr>>,
    },
    /// Smoothly blend between convolution zone slot A (`0.0`) and slot B (`1.0`).
    SetConvolutionBlend { mix: f32, fade_frames: Option<u32> },
    /// Smoothly update the master wet return level of the convolution reverb.
    SetConvolutionWetLevel { wet: f32, fade_frames: Option<u32> },
    /// Update master brick-wall limiter parameters.
    SetLimiter(LimiterConfig),
}

impl Command {
    /// Returns `true` when this command owns heap-backed audio resources that would deallocate if
    /// dropped on the real-time audio thread.
    #[inline]
    #[must_use]
    pub const fn carries_resource(&self) -> bool {
        matches!(
            self,
            Self::PlayMemory { .. }
                | Self::PlayStream { .. }
                | Self::SetConvolutionIr { .. }
                | Self::SetConvolutionSlotIr { .. }
        )
    }
}

/// Owned audio resources handed back from the audio thread to the game thread for deallocation.
///
/// The audio thread NEVER drops an `Arc<SoundData>`, `Box<StreamVoiceSource>`, or
/// `Arc<PreparedIr>` directly; instead it moves them into the lock-free retirement queue so
/// `dealloc` runs off the RT thread.
pub enum RetiredResource {
    Memory(Arc<SoundData>),
    Stream(Box<StreamVoiceSource>),
    ConvolutionIr(Arc<PreparedIr>),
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
    /// A voice was stolen or evicted by voice stealing or a concurrency group rule.
    VoiceStolen {
        voice_id: VoiceId,
        by_voice_id: VoiceId,
        mixer_frame: u64,
    },
    /// A play command could not start because of priority or concurrency group limits.
    VoiceRejected { voice_id: VoiceId, mixer_frame: u64 },
    /// A looping voice moved into a virtual slot while silent or out of range.
    VoiceVirtualized { voice_id: VoiceId, mixer_frame: u64 },
    /// A virtualized voice became audible again and resumed on a real voice slot.
    VoiceRealized { voice_id: VoiceId, mixer_frame: u64 },
}
