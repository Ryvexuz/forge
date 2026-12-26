//! High-level game-thread audio engine controller supporting both deterministic offline rendering
//! and real-time live playback through `platform/audio-device`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use crate::command::{AudioEvent, Command, RetiredResource};
use crate::concurrency::{ConcurrencyGroupConfig, ConcurrencyGroupId};
use crate::convolver::PreparedIr;
use crate::cue::{DeterministicRng, ResolvedCue, SoundCue};
use crate::decode::{SoundData, load_file, load_wav_bytes};
use crate::effects::{
    BusId, DuckingConfig, HdrConfig, LimiterConfig, ReverbParams, VoiceModConfig, db_to_linear,
};
use crate::error::AudioError;
use crate::limits::AudioLimits;
use crate::mixer::{Mixer, MixerConfig};
use crate::output::LiveOutput;
use crate::queue::{QueueConsumer, QueueProducer, spsc_queue};
use crate::resampler::LoopRegion;
use crate::spatial::{
    DopplerConfig, Listener, ListenerOutputMode, OcclusionQuery, OcclusionResult,
    ReverbZoneManager, Source3D, SpeakerLayout,
};
use crate::stream::StreamWorker;
use crate::submix::{BusEffectSpec, SubmixGraphDesc};
use crate::voice::{PlayParams, VoiceId};

const COMMAND_QUEUE_CAP: usize = 4_096;
const RETIRE_QUEUE_CAP: usize = 4_096;
const EVENT_QUEUE_CAP: usize = 4_096;

/// Top-level configuration for [`AudioEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    pub mixer: MixerConfig,
    /// Deterministic PRNG seed for [`SoundCue`] randomization.
    pub rng_seed: u64,
    /// Block size used by the live output bridge (in frames).
    pub live_block_frames: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            mixer: MixerConfig::default(),
            rng_seed: 0x5EED_A0D1_0000_0001,
            live_block_frames: 256,
        }
    }
}

enum EngineBackend {
    Offline(Box<Mixer>),
    Live(LiveOutput),
}

/// Game-thread controller for the real-time audio engine.
///
/// Sends commands lock-free to the [`Mixer`], reclaims finished resources on the game thread so
/// the audio callback never deallocates, drives disk streaming via [`StreamWorker`], and runs
/// occlusion + reverb zone hooks.
pub struct AudioEngine {
    sample_rate: u32,
    layout: SpeakerLayout,
    submix_desc: SubmixGraphDesc,
    next_voice_id: u64,
    cmd_tx: QueueProducer<Command>,
    retire_rx: QueueConsumer<RetiredResource>,
    event_rx: QueueConsumer<AudioEvent>,
    backend: EngineBackend,
    stream_worker: Option<StreamWorker>,
    rng: DeterministicRng,
    listener: Listener,
    reverb_zones: ReverbZoneManager,
    tracked_spatial: BTreeMap<VoiceId, [f32; 3]>,
    pending_events: Vec<AudioEvent>,
    reclaimed_count: u64,
}

impl AudioEngine {
    /// Creates an engine in deterministic offline render mode (requires no audio hardware),
    /// rejecting invalid or cyclic custom submix graphs with [`AudioError::InvalidConfig`].
    pub fn try_new_offline(config: EngineConfig) -> Result<Self, AudioError> {
        let submix_desc = config
            .mixer
            .submix_graph
            .clone()
            .unwrap_or_else(SubmixGraphDesc::default_five_bus);
        let (cmd_tx, cmd_rx) = spsc_queue(COMMAND_QUEUE_CAP);
        let (retire_tx, retire_rx) = spsc_queue(RETIRE_QUEUE_CAP);
        let (event_tx, event_rx) = spsc_queue(EVENT_QUEUE_CAP);
        let reverb_default = config.mixer.reverb;
        let mixer = Mixer::try_new(config.mixer, cmd_rx, retire_tx, event_tx)?;
        Ok(Self {
            sample_rate: mixer.sample_rate(),
            layout: mixer.layout(),
            submix_desc,
            next_voice_id: 1,
            cmd_tx,
            retire_rx,
            event_rx,
            backend: EngineBackend::Offline(Box::new(mixer)),
            stream_worker: None,
            rng: DeterministicRng::seeded(config.rng_seed),
            listener: Listener::default(),
            reverb_zones: ReverbZoneManager::new(reverb_default),
            tracked_spatial: BTreeMap::new(),
            pending_events: Vec::new(),
            reclaimed_count: 0,
        })
    }

    /// Creates an engine in deterministic offline render mode (panics if a custom submix graph is
    /// invalid; use [`Self::try_new_offline`] to handle validation errors).
    #[must_use]
    pub fn new_offline(config: EngineConfig) -> Self {
        Self::try_new_offline(config).expect("valid offline audio engine config")
    }

    /// Creates an engine outputting live audio through `platform/audio-device`.
    pub fn new_live(config: EngineConfig) -> Result<Self, AudioError> {
        let submix_desc = config
            .mixer
            .submix_graph
            .clone()
            .unwrap_or_else(SubmixGraphDesc::default_five_bus);
        let (cmd_tx, cmd_rx) = spsc_queue(COMMAND_QUEUE_CAP);
        let (retire_tx, retire_rx) = spsc_queue(RETIRE_QUEUE_CAP);
        let (event_tx, event_rx) = spsc_queue(EVENT_QUEUE_CAP);
        let reverb_default = config.mixer.reverb;
        let mixer = Mixer::try_new(config.mixer, cmd_rx, retire_tx, event_tx)?;
        let sr = mixer.sample_rate();
        let layout = mixer.layout();
        let live = LiveOutput::start(mixer, config.live_block_frames)?;
        Ok(Self {
            sample_rate: sr,
            layout,
            submix_desc,
            next_voice_id: 1,
            cmd_tx,
            retire_rx,
            event_rx,
            backend: EngineBackend::Live(live),
            stream_worker: None,
            rng: DeterministicRng::seeded(config.rng_seed),
            listener: Listener::default(),
            reverb_zones: ReverbZoneManager::new(reverb_default),
            tracked_spatial: BTreeMap::new(),
            pending_events: Vec::new(),
            reclaimed_count: 0,
        })
    }

    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub const fn layout(&self) -> SpeakerLayout {
        self.layout
    }

    #[must_use]
    pub const fn channels(&self) -> usize {
        self.layout.channels()
    }

    /// Resolves a submix bus handle by name (case-insensitive).
    #[must_use]
    pub fn bus_id_by_name(&self, name: &str) -> Option<BusId> {
        self.submix_desc.find_by_name(name)
    }

    /// Current offline mixer clock frame (`None` in live mode).
    #[must_use]
    pub fn offline_frame(&self) -> Option<u64> {
        match &self.backend {
            EngineBackend::Offline(m) => Some(m.mixer_frame()),
            EngineBackend::Live(_) => None,
        }
    }

    /// The frame that the mixer renders next, to start sounds at a certain time.
    #[must_use]
    pub fn frame(&self) -> u64 {
        match &self.backend {
            EngineBackend::Offline(m) => m.mixer_frame(),
            EngineBackend::Live(live) => live.frame(),
        }
    }

    /// The loudest sample that was put out since the last time someone asked, for level meters.
    /// `1.0` is as loud as it gets.
    pub fn take_peak(&mut self) -> f32 {
        match &mut self.backend {
            EngineBackend::Offline(m) => m.take_peak(),
            EngineBackend::Live(live) => live.take_peak(),
        }
    }

    /// Lookahead limiter latency in frames (offline mode only; returns `None` in live mode).
    #[must_use]
    pub fn limiter_latency_frames(&self) -> Option<usize> {
        match &self.backend {
            EngineBackend::Offline(m) => Some(m.limiter_latency_frames()),
            EngineBackend::Live(_) => None,
        }
    }

    /// Allocates the next unique [`VoiceId`].
    pub fn alloc_voice_id(&mut self) -> VoiceId {
        let id = VoiceId(self.next_voice_id);
        self.next_voice_id = self.next_voice_id.wrapping_add(1).max(1);
        id
    }

    /// Decodes a WAV, FLAC, Ogg Vorbis, or Ogg Opus file completely into memory.
    pub fn load_file(path: &Path, limits: &AudioLimits) -> Result<Arc<SoundData>, AudioError> {
        load_file(path, limits).map(SoundData::into_shared)
    }

    /// Decodes a WAV payload from raw bytes into memory.
    pub fn load_wav_bytes(
        bytes: &[u8],
        limits: &AudioLimits,
    ) -> Result<Arc<SoundData>, AudioError> {
        load_wav_bytes(bytes, limits).map(SoundData::into_shared)
    }

    /// Plays an in-memory sound clip with default 2D parameters on `bus`.
    pub fn play_memory(
        &mut self,
        data: Arc<SoundData>,
        bus: BusId,
        gain: f32,
    ) -> Result<VoiceId, AudioError> {
        let id = self.alloc_voice_id();
        let mut params = PlayParams::new(id);
        params.bus = bus;
        params.gain = gain;
        params.copy_markers_from(&data);
        self.play_memory_with_params(data, params)?;
        Ok(id)
    }

    /// Plays an in-memory sound clip with full custom [`PlayParams`].
    pub fn play_memory_with_params(
        &mut self,
        data: Arc<SoundData>,
        params: PlayParams,
    ) -> Result<VoiceId, AudioError> {
        let id = params.voice_id;
        if let Some(sp) = params.spatial {
            self.tracked_spatial.insert(id, sp.position);
        }
        self.send(Command::PlayMemory { params, data })?;
        Ok(id)
    }

    /// Opens a long audio file (`WAV`, `FLAC`, `Ogg Vorbis`, or `Ogg Opus`) on the background
    /// disk-streaming worker thread and begins playing it with `params`.
    pub fn play_stream(
        &mut self,
        path: &Path,
        limits: &AudioLimits,
        loop_region: Option<LoopRegion>,
        mut params: PlayParams,
    ) -> Result<VoiceId, AudioError> {
        let worker = self.stream_worker.get_or_insert_with(StreamWorker::new);
        let source = worker.open_stream(path, limits, loop_region, params.start_offset_frames)?;
        params.loop_region = loop_region;
        let id = params.voice_id;
        if let Some(sp) = params.spatial {
            self.tracked_spatial.insert(id, sp.position);
        }
        self.send(Command::PlayStream {
            params,
            stream: Box::new(source),
        })?;
        Ok(id)
    }

    /// Resolves a randomized [`SoundCue`] using the engine's deterministic RNG and plays it.
    pub fn play_cue(
        &mut self,
        cue: &mut SoundCue,
        start_frame: u64,
        spatial: Option<Source3D>,
    ) -> Result<ResolvedCue, AudioError> {
        let id = self.alloc_voice_id();
        let resolved = cue
            .resolve(id, start_frame, spatial, &mut self.rng)
            .ok_or_else(|| AudioError::InvalidConfig("sound cue has no variations".into()))?;
        self.play_memory_with_params(Arc::clone(&resolved.clip), resolved.params)?;
        Ok(resolved)
    }

    pub fn stop_voice(
        &mut self,
        voice_id: VoiceId,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.tracked_spatial.remove(&voice_id);
        self.send(Command::StopVoice {
            voice_id,
            fade_frames,
        })
    }

    /// Schedules a sample-accurate stop at `stop_frame` (`fade_frames == Some(0)` for a hard cut).
    pub fn stop_voice_at(
        &mut self,
        voice_id: VoiceId,
        stop_frame: u64,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.tracked_spatial.remove(&voice_id);
        self.send(Command::StopVoiceAt {
            voice_id,
            stop_frame,
            fade_frames,
        })
    }

    pub fn stop_all(&mut self, fade_frames: Option<u32>) -> Result<(), AudioError> {
        self.tracked_spatial.clear();
        self.send(Command::StopAll { fade_frames })
    }

    pub fn set_voice_gain(
        &mut self,
        voice_id: VoiceId,
        gain: f32,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetVoiceGain {
            voice_id,
            gain,
            fade_frames,
        })
    }

    pub fn set_voice_pitch(&mut self, voice_id: VoiceId, pitch: f32) -> Result<(), AudioError> {
        self.send(Command::SetVoicePitch { voice_id, pitch })
    }

    pub fn set_voice_spatial(
        &mut self,
        voice_id: VoiceId,
        spatial: Source3D,
    ) -> Result<(), AudioError> {
        self.tracked_spatial.insert(voice_id, spatial.position);
        self.send(Command::SetVoiceSpatial { voice_id, spatial })
    }

    pub fn set_voice_occlusion(
        &mut self,
        voice_id: VoiceId,
        occlusion: OcclusionResult,
    ) -> Result<(), AudioError> {
        self.send(Command::SetVoiceOcclusion {
            voice_id,
            occlusion,
        })
    }

    /// Updates a playing or virtualized voice's user low-pass cutoff frequency in Hz.
    pub fn set_voice_low_pass(
        &mut self,
        voice_id: VoiceId,
        cutoff_hz: Option<f32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetVoiceLowPass {
            voice_id,
            cutoff_hz,
        })
    }

    /// Updates a playing or virtualized voice's per-voice LFO / ADSR modulation config.
    pub fn set_voice_modulation(
        &mut self,
        voice_id: VoiceId,
        modulation: VoiceModConfig,
    ) -> Result<(), AudioError> {
        self.send(Command::SetVoiceModulation {
            voice_id,
            modulation,
        })
    }

    /// Updates the mixer's HDR loudness window configuration.
    pub fn set_hdr_config(&mut self, config: HdrConfig) -> Result<(), AudioError> {
        self.send(Command::SetHdrConfig(config))
    }

    pub fn set_voice_reverb_send(
        &mut self,
        voice_id: VoiceId,
        send: f32,
    ) -> Result<(), AudioError> {
        self.send(Command::SetVoiceReverbSend { voice_id, send })
    }

    pub fn set_listener(&mut self, listener: Listener) -> Result<(), AudioError> {
        self.listener = listener;
        self.send(Command::SetListener(listener))
    }

    /// Switches the listener between loudspeaker panning (`Speakers`) and binaural HRTF
    /// (`Headphones`) smoothly without clicks.
    pub fn set_listener_output_mode(&mut self, mode: ListenerOutputMode) -> Result<(), AudioError> {
        self.listener.output_mode = mode;
        self.send(Command::SetListener(self.listener))
    }

    pub fn set_doppler(&mut self, doppler: DopplerConfig) -> Result<(), AudioError> {
        self.send(Command::SetDoppler(doppler))
    }

    pub fn set_bus_volume(
        &mut self,
        bus: BusId,
        volume: f32,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetBusVolume {
            bus,
            volume,
            fade_frames,
        })
    }

    pub fn set_bus_volume_db(
        &mut self,
        bus: BusId,
        volume_db: f32,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.set_bus_volume(bus, db_to_linear(volume_db), fade_frames)
    }

    pub fn set_bus_mute(
        &mut self,
        bus: BusId,
        muted: bool,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetBusMute {
            bus,
            muted,
            fade_frames,
        })
    }

    pub fn set_bus_low_pass(
        &mut self,
        bus: BusId,
        cutoff_hz: Option<f32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetBusLowPass { bus, cutoff_hz })
    }

    pub fn set_bus_reverb_send(&mut self, bus: BusId, send: f32) -> Result<(), AudioError> {
        self.send(Command::SetBusReverbSend { bus, send })
    }

    /// Updates one insert effect slot on `bus` without allocating on the audio thread.
    pub fn set_bus_effect(
        &mut self,
        bus: BusId,
        slot: usize,
        effect: BusEffectSpec,
    ) -> Result<(), AudioError> {
        self.send(Command::SetBusEffect { bus, slot, effect })
    }

    /// Smoothly updates an existing auxiliary send gain between `from` and `to`.
    pub fn set_bus_send(&mut self, from: BusId, to: BusId, gain: f32) -> Result<(), AudioError> {
        self.send(Command::SetBusSend { from, to, gain })
    }

    /// Configures a bounded concurrency group limiting simultaneous instances.
    pub fn set_concurrency_group(
        &mut self,
        group: ConcurrencyGroupId,
        config: ConcurrencyGroupConfig,
    ) -> Result<(), AudioError> {
        self.send(Command::SetConcurrencyGroup { group, config })
    }

    /// Clears limits on a concurrency group.
    pub fn clear_concurrency_group(&mut self, group: ConcurrencyGroupId) -> Result<(), AudioError> {
        self.send(Command::ClearConcurrencyGroup { group })
    }

    pub fn set_ducking(&mut self, cfg: DuckingConfig) -> Result<(), AudioError> {
        self.send(Command::SetDucking(cfg))
    }

    pub fn set_reverb_params(&mut self, params: ReverbParams) -> Result<(), AudioError> {
        self.send(Command::SetReverbParams(params))
    }

    /// Smoothly crossfades the partitioned convolution reverb to a new prepared zone IR.
    pub fn set_convolution_ir(
        &mut self,
        ir: Option<Arc<PreparedIr>>,
        blend_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetConvolutionIr { ir, blend_frames })
    }

    /// Loads a prepared IR directly into convolution zone slot `0` (A) or `1` (B) for continuous
    /// two-zone blending via [`Self::set_convolution_blend`].
    pub fn set_convolution_slot_ir(
        &mut self,
        slot: usize,
        ir: Option<Arc<PreparedIr>>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetConvolutionSlotIr { slot, ir })
    }

    /// Smoothly blends between convolution zone slot A (`0.0`) and slot B (`1.0`).
    pub fn set_convolution_blend(
        &mut self,
        mix: f32,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetConvolutionBlend { mix, fade_frames })
    }

    /// Smoothly updates the master wet return level of the convolution reverb.
    pub fn set_convolution_wet_level(
        &mut self,
        wet: f32,
        fade_frames: Option<u32>,
    ) -> Result<(), AudioError> {
        self.send(Command::SetConvolutionWetLevel { wet, fade_frames })
    }

    pub fn set_limiter(&mut self, cfg: LimiterConfig) -> Result<(), AudioError> {
        self.send(Command::SetLimiter(cfg))
    }

    /// Mutable access to the environmental [`ReverbZoneManager`].
    pub fn reverb_zones_mut(&mut self) -> &mut ReverbZoneManager {
        &mut self.reverb_zones
    }

    /// Evaluates environmental reverb zones at the listener and per-voice occlusion + reverb
    /// zone sends for all tracked 3D voices, sending smooth parameter updates to the mixer.
    pub fn update_environment(
        &mut self,
        occlusion_hook: Option<&dyn OcclusionQuery>,
    ) -> Result<(), AudioError> {
        let (listener_reverb, listener_zone_send) =
            self.reverb_zones.evaluate(self.listener.position);
        self.send(Command::SetReverbParams(listener_reverb))?;

        let listener_pos = self.listener.position;
        let voices: Vec<(VoiceId, [f32; 3])> = self
            .tracked_spatial
            .iter()
            .map(|(&id, &pos)| (id, pos))
            .collect();

        for (voice_id, src_pos) in voices {
            if let Some(hook) = occlusion_hook {
                let occ = hook.query(listener_pos, src_pos);
                self.send(Command::SetVoiceOcclusion {
                    voice_id,
                    occlusion: occ,
                })?;
            }
            let (_, src_zone_send) = self.reverb_zones.evaluate(src_pos);
            let combined_send = src_zone_send.max(listener_zone_send);
            if combined_send > 0.0 || !self.reverb_zones.zones().is_empty() {
                self.send(Command::SetVoiceReverbSend {
                    voice_id,
                    send: combined_send,
                })?;
            }
        }
        Ok(())
    }

    /// Reclaims and drops all finished `Arc<SoundData>` / stream resources sent back from the
    /// audio thread, returning how many resources were freed during this call.
    pub fn reclaim_retired(&mut self) -> usize {
        let mut freed = 0usize;
        while let Some(res) = self.retire_rx.try_pop() {
            drop(res);
            freed += 1;
            self.reclaimed_count = self.reclaimed_count.saturating_add(1);
        }
        freed
    }

    /// Total number of retired audio resources reclaimed on the game thread so far.
    #[must_use]
    pub const fn total_reclaimed(&self) -> u64 {
        self.reclaimed_count
    }

    /// Drains all pending lock-free mixer events and reclaims any retired resources.
    pub fn poll_events(&mut self) -> Vec<AudioEvent> {
        self.reclaim_retired();
        while let Some(ev) = self.event_rx.try_pop() {
            if let AudioEvent::VoiceFinished { voice_id, .. }
            | AudioEvent::VoiceStolen { voice_id, .. }
            | AudioEvent::VoiceRejected { voice_id, .. } = ev
            {
                self.tracked_spatial.remove(&voice_id);
            }
            self.pending_events.push(ev);
        }
        std::mem::take(&mut self.pending_events)
    }

    /// Blocks until the background streaming worker finishes one refill pass over active streams.
    pub fn sync_streams(&self) {
        if let Some(worker) = &self.stream_worker {
            worker.sync_pump();
        }
    }

    /// Renders interleaved `f32` audio into `out` (offline mode only).
    pub fn render_block(&mut self, out: &mut [f32]) -> Result<usize, AudioError> {
        match &mut self.backend {
            EngineBackend::Offline(mixer) => Ok(mixer.render_block(out)),
            EngineBackend::Live(_) => Err(AudioError::InvalidConfig(
                "render_block is only available in offline mode".into(),
            )),
        }
    }

    /// Convenience helper allocating and rendering `frames` interleaved `f32` frames (offline mode).
    pub fn render_frames(&mut self, frames: usize) -> Result<Vec<f32>, AudioError> {
        let mut out = vec![0.0_f32; frames * self.channels()];
        self.render_block(&mut out)?;
        Ok(out)
    }

    /// Borrows the underlying [`Mixer`] directly (offline mode only).
    #[must_use]
    pub fn offline_mixer_mut(&mut self) -> Option<&mut Mixer> {
        match &mut self.backend {
            EngineBackend::Offline(m) => Some(m),
            EngineBackend::Live(_) => None,
        }
    }

    fn send(&mut self, cmd: Command) -> Result<(), AudioError> {
        self.reclaim_retired();
        self.cmd_tx.try_push(cmd).map_err(|_| AudioError::QueueFull)
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if let EngineBackend::Live(ref mut live) = self.backend {
            live.stop();
        }
        let _ = self.reclaim_retired();
    }
}
