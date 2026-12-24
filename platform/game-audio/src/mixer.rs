//! Real-time lock-free game audio mixer with virtual voices, concurrency groups, and an acyclic
//! named submix graph.
//!
//! # Real-time guarantee
//! [`Mixer::render_block`] NEVER allocates heap memory, NEVER deallocates heap memory, NEVER
//! locks a mutex, NEVER touches the filesystem, and NEVER blocks. All buffers, real voices
//! (`>= 128`), virtual voices, concurrency tables, submix graph nodes/effects, resampler tables,
//! reverb delay lines, and limiter lookahead rings are allocated once inside [`Mixer::try_new`].
//! Finished sounds and streams are moved into the lock-free `retire_tx` queue to be dropped on
//! the game/control thread.

use crate::command::{AudioEvent, Command, RetiredResource};
use crate::concurrency::{ConcurrencyRule, ConcurrencyTable};
use crate::effects::{
    BusId, DEFAULT_SMOOTH_MS, DuckingConfig, FdnReverb, LimiterConfig, LookaheadLimiter,
    ReverbParams, SidechainDucker,
};
use crate::error::AudioError;
use crate::queue::{QueueConsumer, QueueProducer};
use crate::resampler::SincTable;
use crate::spatial::{DopplerConfig, Listener, SpeakerLayout, evaluate_spatial};
use crate::submix::{SubmixGraphDesc, SubmixRuntime};
use crate::voice::{
    DeclickTail, PlayParams, RenderOutcome, StealPolicy, VirtualVoiceSlot, VirtualizeMode, VoiceId,
    VoiceLifecycle, VoicePriority, VoiceSlot, VoiceSource,
};

/// Minimum number of real mixing voices guaranteed by the mixer.
pub const MIN_VOICES: usize = 128;
/// Default pre-allocated virtual voice pool capacity.
pub const DEFAULT_MAX_VIRTUAL_VOICES: usize = 1_024;
/// Default linear audibility threshold below which looping voices virtualize (`-80 dB`).
pub const DEFAULT_VIRTUALIZE_THRESHOLD: f32 = 1e-4;
/// Hysteresis multiplier for waking a virtualized voice back to a real slot.
const VIRTUALIZE_WAKE_HYSTERESIS: f32 = 1.25;
/// Number of pre-allocated declick fade-out tails for stolen voices.
const MAX_DECLICK_TAILS: usize = 32;
/// Default stolen-voice micro-fade length in frames (~2.7 ms at 48 kHz).
const DEFAULT_STEAL_DECLICK_FRAMES: u32 = 128;

/// Static configuration for constructing a [`Mixer`].
#[derive(Debug, Clone, PartialEq)]
pub struct MixerConfig {
    /// Output sample rate in Hz (default `48_000`).
    pub sample_rate: u32,
    /// Output speaker layout (`Stereo`, `Surround51`, or `Surround71`).
    pub layout: SpeakerLayout,
    /// Number of simultaneous real voice slots (clamped to at least `128`).
    pub max_voices: usize,
    /// Number of pre-allocated virtual voice slots for silent/out-of-range looping sounds.
    pub max_virtual_voices: usize,
    /// Linear audibility threshold below which looping voices demote to virtual slots.
    pub virtualize_threshold: f32,
    /// Maximum frames rendered per internal sub-block (pre-allocates bus scratch buffers).
    pub max_block_frames: usize,
    /// Voice-stealing tie-break policy when all real slots are active.
    pub steal_policy: StealPolicy,
    /// Global Doppler physics settings.
    pub doppler: DopplerConfig,
    /// Music-under-Voice side-chain ducking settings.
    pub ducking: DuckingConfig,
    /// Shared algorithmic reverb settings.
    pub reverb: ReverbParams,
    /// Master brick-wall limiter settings.
    pub limiter: LimiterConfig,
    /// Optional override for default click-free gain/stop smoothing ramp length in frames.
    pub smooth_frames: Option<u32>,
    /// Forces the portable scalar resampler path instead of runtime-detected AVX2+FMA.
    pub force_scalar_resampler: bool,
    /// Optional custom acyclic submix graph (`None` uses the default five-bus layout).
    pub submix_graph: Option<SubmixGraphDesc>,
}

impl Default for MixerConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            layout: SpeakerLayout::Stereo,
            max_voices: MIN_VOICES,
            max_virtual_voices: DEFAULT_MAX_VIRTUAL_VOICES,
            virtualize_threshold: DEFAULT_VIRTUALIZE_THRESHOLD,
            max_block_frames: 1_024,
            steal_policy: StealPolicy::LowestPriorityThenQuietest,
            doppler: DopplerConfig::default(),
            ducking: DuckingConfig::default(),
            reverb: ReverbParams::default(),
            limiter: LimiterConfig::default(),
            smooth_frames: None,
            force_scalar_resampler: false,
            submix_graph: None,
        }
    }
}

/// Real-time audio mixer running on the audio callback thread (or driven synchronously offline).
pub struct Mixer {
    config: MixerConfig,
    channels: usize,
    smooth_frames: u32,
    virtualize_threshold: f32,
    mixer_frame: u64,
    listener: Listener,
    doppler: DopplerConfig,
    sinc_table: SincTable,
    voices: Box<[VoiceSlot]>,
    virtual_voices: Box<[VirtualVoiceSlot]>,
    concurrency: ConcurrencyTable,
    declick_tails: [DeclickTail; MAX_DECLICK_TAILS],
    declick_next: usize,
    submix: SubmixRuntime,
    reverb_send_buf: Box<[f32]>,
    ducker: SidechainDucker,
    reverb: FdnReverb,
    limiter: LookaheadLimiter,
    cmd_rx: QueueConsumer<Command>,
    retire_tx: QueueProducer<RetiredResource>,
    event_tx: QueueProducer<AudioEvent>,
}

impl Mixer {
    /// Allocates all mixer DSP state and scratch buffers upfront, rejecting invalid or cyclic
    /// submix graphs with [`AudioError::InvalidConfig`].
    pub fn try_new(
        mut config: MixerConfig,
        cmd_rx: QueueConsumer<Command>,
        retire_tx: QueueProducer<RetiredResource>,
        event_tx: QueueProducer<AudioEvent>,
    ) -> Result<Self, AudioError> {
        config.sample_rate = config.sample_rate.max(8_000);
        config.max_voices = config.max_voices.max(MIN_VOICES);
        config.max_block_frames = config.max_block_frames.clamp(64, 8_192);
        let virtualize_threshold = if config.virtualize_threshold.is_finite() {
            config.virtualize_threshold.clamp(0.0, 1.0)
        } else {
            DEFAULT_VIRTUALIZE_THRESHOLD
        };
        config.virtualize_threshold = virtualize_threshold;

        let channels = config.layout.channels();
        let smooth_frames = config.smooth_frames.unwrap_or_else(|| {
            ((f64::from(DEFAULT_SMOOTH_MS) * 1e-3 * f64::from(config.sample_rate)).round() as u32)
                .max(64)
        });

        let graph_desc = config
            .submix_graph
            .clone()
            .unwrap_or_else(SubmixGraphDesc::default_five_bus);
        let submix = SubmixRuntime::build(
            &graph_desc,
            config.sample_rate,
            channels,
            config.max_block_frames,
            smooth_frames,
            Some((BusId::VOICE, BusId::MUSIC)),
        )?;

        let voices: Vec<VoiceSlot> = (0..config.max_voices)
            .map(|_| VoiceSlot::new(config.sample_rate, smooth_frames))
            .collect();
        let virtual_voices: Vec<VirtualVoiceSlot> = (0..config.max_virtual_voices)
            .map(|_| VirtualVoiceSlot::empty(config.sample_rate))
            .collect();
        let reverb_send_buf = vec![0.0_f32; config.max_block_frames * 2].into_boxed_slice();
        let sinc_table = SincTable::new_with_simd(!config.force_scalar_resampler);

        Ok(Self {
            channels,
            smooth_frames,
            virtualize_threshold,
            mixer_frame: 0,
            listener: Listener::default(),
            doppler: config.doppler,
            sinc_table,
            voices: voices.into_boxed_slice(),
            virtual_voices: virtual_voices.into_boxed_slice(),
            concurrency: ConcurrencyTable::default(),
            declick_tails: [DeclickTail::empty(); MAX_DECLICK_TAILS],
            declick_next: 0,
            submix,
            reverb_send_buf,
            ducker: SidechainDucker::new(config.sample_rate, config.ducking),
            reverb: FdnReverb::new(config.sample_rate, config.reverb),
            limiter: LookaheadLimiter::new(config.sample_rate, channels, config.limiter),
            cmd_rx,
            retire_tx,
            event_tx,
            config,
        })
    }

    /// Convenience constructor matching the original infallible API (panics on invalid custom
    /// submix graph; use [`Self::try_new`] when validating untrusted custom graphs).
    #[must_use]
    pub fn new(
        config: MixerConfig,
        cmd_rx: QueueConsumer<Command>,
        retire_tx: QueueProducer<RetiredResource>,
        event_tx: QueueProducer<AudioEvent>,
    ) -> Self {
        Self::try_new(config, cmd_rx, retire_tx, event_tx).expect("valid mixer configuration")
    }

    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    #[must_use]
    pub const fn channels(&self) -> usize {
        self.channels
    }

    #[must_use]
    pub const fn layout(&self) -> SpeakerLayout {
        self.config.layout
    }

    #[must_use]
    pub const fn mixer_frame(&self) -> u64 {
        self.mixer_frame
    }

    #[must_use]
    pub const fn limiter_latency_frames(&self) -> usize {
        self.limiter.latency_frames()
    }

    #[must_use]
    pub const fn is_using_avx2(&self) -> bool {
        self.sinc_table.is_using_avx2()
    }

    #[must_use]
    pub fn submix_count(&self) -> usize {
        self.submix.nodes.len()
    }

    #[must_use]
    pub fn active_voice_count(&self) -> usize {
        self.voices
            .iter()
            .filter(|v| {
                matches!(
                    v.lifecycle,
                    VoiceLifecycle::Active
                        | VoiceLifecycle::Stopping
                        | VoiceLifecycle::Virtualizing
                )
            })
            .count()
    }

    #[must_use]
    pub fn virtual_voice_count(&self) -> usize {
        self.virtual_voices.iter().filter(|v| v.active).count()
    }

    /// Renders interleaved `f32` audio frames into `out` (`out.len()` must be a multiple of
    /// `self.channels()`). Returns the number of frames rendered.
    ///
    /// **Zero allocations, zero deallocations, zero locks, zero blocking.**
    pub fn render_block(&mut self, out: &mut [f32]) -> usize {
        let ch = self.channels;
        if ch == 0 || out.len() < ch {
            return 0;
        }
        let total_frames = out.len() / ch;
        let max_sub = self.config.max_block_frames;
        let mut rendered = 0usize;

        while rendered < total_frames {
            let frames = (total_frames - rendered).min(max_sub);
            let slice = &mut out[rendered * ch..(rendered + frames) * ch];
            self.render_subblock(slice, frames);
            rendered += frames;
        }
        rendered
    }

    fn render_subblock(&mut self, out: &mut [f32], frames: usize) {
        let ch = self.channels;
        let sample_count = frames * ch;
        let bus_count = self.submix.nodes.len();

        // 1. Flush any previously finished voices into the lock-free retire queue.
        self.flush_pending_retirements();

        // 2. Drain all pending lock-free commands.
        while let Some(cmd) = self.cmd_rx.try_pop() {
            self.apply_command(cmd);
        }

        // 3. Clear per-bus accumulation buffers and stereo reverb send buffer.
        for node in self.submix.nodes.iter_mut() {
            node.buffer[..sample_count].fill(0.0);
        }
        self.reverb_send_buf[..frames * 2].fill(0.0);

        // 4. Advance virtual voices in O(1) per voice without running DSP.
        let block_start = self.mixer_frame;
        {
            let event_tx = &mut self.event_tx;
            for virt in self.virtual_voices.iter_mut() {
                if virt.active {
                    virt.advance_block(block_start, frames, |voice_id, marker_id, mixer_frame| {
                        let _ = event_tx.try_push(AudioEvent::MarkerPassed {
                            voice_id,
                            marker_id,
                            mixer_frame,
                        });
                    });
                }
            }
        }

        // 5. Mix all active real voices into their target submix bus buffers.
        let mut ready_to_virtualize_mask = [false; 512];
        let track_cap = self.voices.len().min(ready_to_virtualize_mask.len());
        let mut any_virtualizing_done = false;
        {
            let sinc = &self.sinc_table;
            let nodes = &mut self.submix.nodes;
            let reverb_send = &mut self.reverb_send_buf;
            let event_tx = &mut self.event_tx;

            for (slot_idx, voice) in self.voices.iter_mut().enumerate() {
                if !matches!(
                    voice.lifecycle,
                    VoiceLifecycle::Active
                        | VoiceLifecycle::Stopping
                        | VoiceLifecycle::Virtualizing
                ) {
                    continue;
                }
                let bus_idx = voice.bus.index().min(bus_count - 1);
                let outcome = voice.render_into(
                    sinc,
                    block_start,
                    ch,
                    frames,
                    &mut nodes[bus_idx].buffer[..sample_count],
                    &mut reverb_send[..frames * 2],
                    |voice_id, marker_id, mixer_frame| {
                        let _ = event_tx.try_push(AudioEvent::MarkerPassed {
                            voice_id,
                            marker_id,
                            mixer_frame,
                        });
                    },
                );
                match outcome {
                    RenderOutcome::Running => {}
                    RenderOutcome::Finished => {
                        let _ = event_tx.try_push(AudioEvent::VoiceFinished {
                            voice_id: voice.id,
                            mixer_frame: block_start + frames as u64,
                        });
                    }
                    RenderOutcome::ReadyToVirtualize => {
                        if slot_idx < track_cap {
                            ready_to_virtualize_mask[slot_idx] = true;
                            any_virtualizing_done = true;
                        }
                    }
                }
            }
        }

        // Complete any real -> virtual transitions whose click-free fade-out just finished.
        if any_virtualizing_done {
            for (slot_idx, &ready) in ready_to_virtualize_mask[..track_cap].iter().enumerate() {
                if ready {
                    self.demote_real_slot_to_virtual(slot_idx);
                }
            }
        }

        // 6. Mix any stolen-voice micro-fade declick tails into their original buses.
        for tail in &mut self.declick_tails {
            if tail.active {
                let bus_idx = tail.bus.index().min(bus_count - 1);
                tail.mix_into(
                    &mut self.submix.nodes[bus_idx].buffer[..sample_count],
                    ch,
                    frames,
                );
            }
        }

        // 7. Retire voices that finished during this block (never drops on RT thread).
        self.flush_pending_retirements();

        // 8. Evaluate the acyclic submix graph in topological order (leaves -> parents -> Master).
        let duck_sc_idx = BusId::VOICE.index();
        let duck_tgt_idx = BusId::MUSIC.index();
        let SubmixRuntime { nodes, topo_order } = &mut self.submix;

        for &idx in topo_order.iter() {
            if idx == BusId::MASTER.index() {
                // Sum shared FDN reverb return into Master before Master strip/effects/limiter.
                self.reverb.process_add(
                    &self.reverb_send_buf[..frames * 2],
                    &mut nodes[idx].buffer[..sample_count],
                    ch,
                    frames,
                );
                let node = &mut nodes[idx];
                node.strip
                    .process_in_place(&mut node.buffer[..sample_count], ch, frames, None);
                for eff in &mut node.effects {
                    eff.process_in_place(&mut node.buffer[..sample_count], ch, frames);
                }
                continue;
            }

            {
                let node = &mut nodes[idx];
                node.strip.process_in_place(
                    &mut node.buffer[..sample_count],
                    ch,
                    frames,
                    Some(&mut self.reverb_send_buf[..frames * 2]),
                );
                for eff in &mut node.effects {
                    eff.process_in_place(&mut node.buffer[..sample_count], ch, frames);
                }
            }

            // Apply Music-under-Voice side-chain ducking (topological sort guarantees Voice ran earlier).
            if idx == duck_tgt_idx && duck_sc_idx < bus_count && duck_sc_idx != duck_tgt_idx {
                let (music_node, voice_node) = borrow_two_nodes(nodes, duck_tgt_idx, duck_sc_idx);
                self.ducker.process(
                    &voice_node.buffer[..sample_count],
                    &mut music_node.buffer[..sample_count],
                    ch,
                    frames,
                );
            }

            // Route processed submix into its primary parent bus.
            if let Some(parent_idx) = nodes[idx].parent {
                let (src_node, dst_node) = borrow_two_nodes(nodes, idx, parent_idx);
                for i in 0..sample_count {
                    dst_node.buffer[i] += src_node.buffer[i];
                }
            }

            // Route processed submix into each auxiliary send target.
            let send_count = nodes[idx].send_count;
            for s_idx in 0..send_count {
                let target_idx = nodes[idx].sends[s_idx].0;
                if target_idx < bus_count && target_idx != idx {
                    let (src_node, dst_node) = borrow_two_nodes(nodes, idx, target_idx);
                    let smoother = &mut src_node.sends[s_idx].1;
                    for frame in 0..frames {
                        let g = smoother.next_value();
                        if g > 1e-6 {
                            let base = frame * ch;
                            for c in 0..ch {
                                dst_node.buffer[base + c] += src_node.buffer[base + c] * g;
                            }
                        }
                    }
                }
            }
        }

        // 9. Brick-wall lookahead limiter on Master bus.
        let master_idx = BusId::MASTER.index();
        self.limiter.process_in_place(
            &mut self.submix.nodes[master_idx].buffer[..sample_count],
            frames,
        );

        // 10. Copy Master bus into caller's output slice and advance sample clock.
        out[..sample_count].copy_from_slice(&self.submix.nodes[master_idx].buffer[..sample_count]);
        self.mixer_frame = self.mixer_frame.wrapping_add(frames as u64);
    }

    fn flush_pending_retirements(&mut self) {
        for voice in self.voices.iter_mut() {
            if voice.lifecycle != VoiceLifecycle::PendingRetire {
                continue;
            }
            if Self::try_retire_source(&mut self.retire_tx, &mut voice.source) {
                voice.lifecycle = VoiceLifecycle::Free;
            }
        }
        for virt in self.virtual_voices.iter_mut() {
            if !virt.pending_retire {
                continue;
            }
            if Self::try_retire_source(&mut self.retire_tx, &mut virt.source) {
                virt.pending_retire = false;
                virt.active = false;
            }
        }
    }

    fn try_retire_source(
        retire_tx: &mut QueueProducer<RetiredResource>,
        source: &mut VoiceSource,
    ) -> bool {
        let taken = std::mem::replace(source, VoiceSource::Empty);
        match taken {
            VoiceSource::Empty => true,
            VoiceSource::Memory(arc) => match retire_tx.try_push(RetiredResource::Memory(arc)) {
                Ok(()) => true,
                Err(RetiredResource::Memory(arc)) => {
                    *source = VoiceSource::Memory(arc);
                    false
                }
                Err(_) => unreachable!(),
            },
            VoiceSource::Stream(stream) => {
                stream.signal_stop();
                match retire_tx.try_push(RetiredResource::Stream(stream)) {
                    Ok(()) => true,
                    Err(RetiredResource::Stream(stream)) => {
                        *source = VoiceSource::Stream(stream);
                        false
                    }
                    Err(_) => unreachable!(),
                }
            }
        }
    }

    fn apply_command(&mut self, cmd: Command) {
        match cmd {
            Command::PlayMemory { params, data } => {
                let sr = data.sample_rate();
                let ch = data.channels();
                self.start_voice(params, VoiceSource::Memory(data), sr, ch);
            }
            Command::PlayStream { params, stream } => {
                let sr = stream.sample_rate();
                let ch = stream.channels();
                self.start_voice(params, VoiceSource::Stream(stream), sr, ch);
            }
            Command::StopVoice {
                voice_id,
                fade_frames,
            } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.begin_stop(fade_frames);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.retire_virtual_slot(v_idx);
                    let _ = self.event_tx.try_push(AudioEvent::VoiceFinished {
                        voice_id,
                        mixer_frame: self.mixer_frame,
                    });
                }
            }
            Command::StopAll { fade_frames } => {
                for voice in self.voices.iter_mut() {
                    if matches!(
                        voice.lifecycle,
                        VoiceLifecycle::Active
                            | VoiceLifecycle::Stopping
                            | VoiceLifecycle::Virtualizing
                    ) {
                        voice.begin_stop(fade_frames);
                    }
                }
                for v_idx in 0..self.virtual_voices.len() {
                    if self.virtual_voices[v_idx].active {
                        let vid = self.virtual_voices[v_idx].id;
                        self.retire_virtual_slot(v_idx);
                        let _ = self.event_tx.try_push(AudioEvent::VoiceFinished {
                            voice_id: vid,
                            mixer_frame: self.mixer_frame,
                        });
                    }
                }
            }
            Command::SetVoiceGain {
                voice_id,
                gain,
                fade_frames,
            } => {
                if let Some(idx) = self.find_voice_index(voice_id) {
                    self.voices[idx].set_user_gain(gain, fade_frames);
                    self.check_real_voice_virtualize(idx);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    let g = if gain.is_finite() {
                        gain.clamp(0.0, 8.0)
                    } else {
                        0.0
                    };
                    self.virtual_voices[v_idx].user_gain = g;
                    let listener = self.listener;
                    let doppler = self.doppler;
                    self.virtual_voices[v_idx].refresh_audibility(&listener, &doppler);
                    self.try_promote_virtual_slot(v_idx);
                }
            }
            Command::SetVoicePitch { voice_id, pitch } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_user_pitch(pitch);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id)
                    && pitch.is_finite()
                {
                    self.virtual_voices[v_idx].user_pitch = pitch.clamp(0.0625, 16.0);
                }
            }
            Command::SetVoiceSpatial { voice_id, spatial } => {
                let listener = self.listener;
                let doppler = self.doppler;
                let layout = self.config.layout;
                if let Some(idx) = self.find_voice_index(voice_id) {
                    self.voices[idx].spatial = Some(spatial);
                    self.voices[idx].update_spatial(&listener, &doppler, layout);
                    self.check_real_voice_virtualize(idx);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.virtual_voices[v_idx].spatial = Some(spatial);
                    self.virtual_voices[v_idx].refresh_audibility(&listener, &doppler);
                    self.try_promote_virtual_slot(v_idx);
                }
            }
            Command::SetVoiceOcclusion {
                voice_id,
                occlusion,
            } => {
                if let Some(idx) = self.find_voice_index(voice_id) {
                    self.voices[idx].set_occlusion(occlusion);
                    self.check_real_voice_virtualize(idx);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.virtual_voices[v_idx].occlusion = occlusion;
                    let listener = self.listener;
                    let doppler = self.doppler;
                    self.virtual_voices[v_idx].refresh_audibility(&listener, &doppler);
                    self.try_promote_virtual_slot(v_idx);
                }
            }
            Command::SetVoiceReverbSend { voice_id, send } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_reverb_send(send);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id)
                    && send.is_finite()
                {
                    self.virtual_voices[v_idx].reverb_send = send.clamp(0.0, 1.0);
                }
            }
            Command::SetListener(listener) => {
                self.listener = listener;
                self.refresh_all_spatial();
            }
            Command::SetDoppler(doppler) => {
                self.doppler = doppler;
                self.refresh_all_spatial();
            }
            Command::SetBusVolume {
                bus,
                volume,
                fade_frames,
            } => {
                if let Some(node) = self.submix.nodes.get_mut(bus.index()) {
                    node.strip.set_volume(volume, fade_frames);
                }
            }
            Command::SetBusMute {
                bus,
                muted,
                fade_frames,
            } => {
                if let Some(node) = self.submix.nodes.get_mut(bus.index()) {
                    node.strip.set_mute(muted, fade_frames);
                }
            }
            Command::SetBusLowPass { bus, cutoff_hz } => {
                if let Some(node) = self.submix.nodes.get_mut(bus.index()) {
                    node.strip.set_low_pass(cutoff_hz);
                }
            }
            Command::SetBusReverbSend { bus, send } => {
                if let Some(node) = self.submix.nodes.get_mut(bus.index()) {
                    node.strip.set_reverb_send(send, None);
                }
            }
            Command::SetBusEffect { bus, slot, effect } => {
                if let Some(node) = self.submix.nodes.get_mut(bus.index())
                    && let Some(eff_slot) = node.effects.get_mut(slot)
                {
                    eff_slot.set_spec(effect, false);
                }
            }
            Command::SetBusSend { from, to, gain } => {
                self.submix
                    .set_send_gain(from, to, gain, self.smooth_frames);
            }
            Command::SetConcurrencyGroup { group, config } => {
                self.concurrency.set(group, config);
            }
            Command::ClearConcurrencyGroup { group } => {
                self.concurrency.clear(group);
            }
            Command::SetDucking(cfg) => {
                self.ducker.set_config(cfg);
            }
            Command::SetReverbParams(params) => {
                self.reverb.set_params(params);
            }
            Command::SetLimiter(cfg) => {
                self.limiter.set_config(cfg);
            }
        }
    }

    fn refresh_all_spatial(&mut self) {
        let listener = self.listener;
        let doppler = self.doppler;
        let layout = self.config.layout;
        for idx in 0..self.voices.len() {
            if matches!(
                self.voices[idx].lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) {
                self.voices[idx].update_spatial(&listener, &doppler, layout);
                self.check_real_voice_virtualize(idx);
            }
        }
        for v_idx in 0..self.virtual_voices.len() {
            if self.virtual_voices[v_idx].active {
                self.virtual_voices[v_idx].refresh_audibility(&listener, &doppler);
                self.try_promote_virtual_slot(v_idx);
            }
        }
    }

    fn check_real_voice_virtualize(&mut self, slot_idx: usize) {
        if self.virtualize_threshold <= 0.0 || self.virtual_voices.is_empty() {
            return;
        }
        let v = &mut self.voices[slot_idx];
        if !v.is_virtualizable() {
            return;
        }
        let target_aud = v.effective_target_gain();
        if v.lifecycle == VoiceLifecycle::Active && target_aud < self.virtualize_threshold {
            v.begin_virtualize();
        } else if v.lifecycle == VoiceLifecycle::Virtualizing
            && target_aud >= self.virtualize_threshold * VIRTUALIZE_WAKE_HYSTERESIS
        {
            v.cancel_virtualize();
        }
    }

    fn demote_real_slot_to_virtual(&mut self, slot_idx: usize) {
        if let Some(v_idx) = self
            .virtual_voices
            .iter()
            .position(VirtualVoiceSlot::is_free)
        {
            let vid = self.voices[slot_idx].id;
            let listener = self.listener;
            let doppler = self.doppler;
            self.voices[slot_idx].demote_into_virtual(
                &mut self.virtual_voices[v_idx],
                &listener,
                &doppler,
            );
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: vid,
                mixer_frame: self.mixer_frame,
            });
        } else {
            // Virtual pool full: stay active or retire cleanly without deallocating on RT thread.
            self.voices[slot_idx].lifecycle = VoiceLifecycle::Active;
            self.voices[slot_idx]
                .fade_smoother
                .set_target(1.0, self.smooth_frames);
        }
    }

    fn try_promote_virtual_slot(&mut self, v_idx: usize) {
        let wake_threshold = self.virtualize_threshold * VIRTUALIZE_WAKE_HYSTERESIS;
        if !self.virtual_voices[v_idx].active
            || self.virtual_voices[v_idx].audibility < wake_threshold
        {
            return;
        }

        let listener = self.listener;
        let doppler = self.doppler;
        let layout = self.config.layout;
        let now = self.mixer_frame;

        if let Some(slot_idx) = self
            .voices
            .iter()
            .position(|v| v.lifecycle == VoiceLifecycle::Free)
        {
            let vid = self.virtual_voices[v_idx].id;
            self.voices[slot_idx].realize_from_virtual(
                &mut self.virtual_voices[v_idx],
                now,
                &listener,
                &doppler,
                layout,
            );
            let _ = self.event_tx.try_push(AudioEvent::VoiceRealized {
                voice_id: vid,
                mixer_frame: now,
            });
            return;
        }

        // All real slots busy: steal a lower-priority (or same-priority strictly quieter) voice.
        let incoming_prio = self.virtual_voices[v_idx].priority;
        let incoming_aud = self.virtual_voices[v_idx].audibility;
        if let Some(victim_idx) = self.select_steal_victim(incoming_prio) {
            let victim = &self.voices[victim_idx];
            let can_replace =
                victim.priority < incoming_prio || victim.current_audibility() < incoming_aud;
            if !can_replace {
                return;
            }
            let incoming_id = self.virtual_voices[v_idx].id;
            if self.evict_real_slot(victim_idx, incoming_id) {
                self.voices[victim_idx].realize_from_virtual(
                    &mut self.virtual_voices[v_idx],
                    now,
                    &listener,
                    &doppler,
                    layout,
                );
                let _ = self.event_tx.try_push(AudioEvent::VoiceRealized {
                    voice_id: incoming_id,
                    mixer_frame: now,
                });
            }
        }
    }

    fn retire_virtual_slot(&mut self, v_idx: usize) {
        let virt = &mut self.virtual_voices[v_idx];
        virt.active = false;
        if !Self::try_retire_source(&mut self.retire_tx, &mut virt.source) {
            virt.pending_retire = true;
        }
    }

    fn find_voice_index(&self, id: VoiceId) -> Option<usize> {
        self.voices.iter().position(|v| {
            v.id == id
                && matches!(
                    v.lifecycle,
                    VoiceLifecycle::Active
                        | VoiceLifecycle::Stopping
                        | VoiceLifecycle::Virtualizing
                )
        })
    }

    fn find_voice_mut(&mut self, id: VoiceId) -> Option<&mut VoiceSlot> {
        let idx = self.find_voice_index(id)?;
        Some(&mut self.voices[idx])
    }

    fn find_virtual_index(&self, id: VoiceId) -> Option<usize> {
        self.virtual_voices
            .iter()
            .position(|v| v.active && v.id == id)
    }

    fn evaluate_initial_audibility_and_dist(&self, params: &PlayParams) -> (f32, f32) {
        let gain = if params.gain.is_finite() {
            params.gain.clamp(0.0, 8.0)
        } else {
            0.0
        };
        let occ = params.occlusion.gain_scale.clamp(0.0, 1.0);
        if let Some(src) = params.spatial {
            let res = evaluate_spatial(&self.listener, &src, &self.doppler, self.config.layout);
            let dx = src.position[0] - self.listener.position[0];
            let dy = src.position[1] - self.listener.position[1];
            let dz = src.position[2] - self.listener.position[2];
            (gain * res.attenuation * occ, dx * dx + dy * dy + dz * dz)
        } else {
            (gain * occ, 0.0)
        }
    }

    /// Enforces any configured concurrency group limit on `params`, evicting one existing voice
    /// in the group if required. Returns `false` if the incoming voice should be rejected.
    fn enforce_concurrency(
        &mut self,
        params: &PlayParams,
        incoming_aud: f32,
        incoming_dist_sq: f32,
    ) -> bool {
        let Some(group_id) = params.concurrency_group else {
            return true;
        };
        let Some(cfg) = self.concurrency.get(group_id) else {
            return true;
        };
        if cfg.max_instances == 0 {
            return false;
        }

        // Count active real + virtual voices in this concurrency group.
        let mut count: usize = 0;
        for v in self.voices.iter() {
            if matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) && v.concurrency_group == Some(group_id)
            {
                count += 1;
            }
        }
        for virt in self.virtual_voices.iter() {
            if virt.active && virt.concurrency_group == Some(group_id) {
                count += 1;
            }
        }
        if count < usize::from(cfg.max_instances) {
            return true;
        }
        if cfg.rule == ConcurrencyRule::RejectNew {
            return false;
        }

        #[derive(Clone, Copy)]
        enum Candidate {
            Real(usize),
            Virtual(usize),
        }

        let listener_pos = self.listener.position;
        let mut best: Option<(Candidate, u64, f32, f32, VoicePriority)> = None;

        let consider = |best: &mut Option<(Candidate, u64, f32, f32, VoicePriority)>,
                        cand: Candidate,
                        birth: u64,
                        aud: f32,
                        dist_sq: f32,
                        prio: VoicePriority| {
            let take = match *best {
                None => true,
                Some((_, b_birth, b_aud, b_dist, b_prio)) => match cfg.rule {
                    ConcurrencyRule::RejectNew => false,
                    ConcurrencyRule::StopOldest => birth < b_birth,
                    ConcurrencyRule::StopQuietest => aud < b_aud,
                    ConcurrencyRule::StopFarthest => dist_sq > b_dist,
                    ConcurrencyRule::StopLowestPriority => {
                        prio < b_prio || (prio == b_prio && aud < b_aud)
                    }
                },
            };
            if take {
                *best = Some((cand, birth, aud, dist_sq, prio));
            }
        };

        for (i, v) in self.voices.iter().enumerate() {
            if matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) && v.concurrency_group == Some(group_id)
            {
                consider(
                    &mut best,
                    Candidate::Real(i),
                    v.birth_frame,
                    v.current_audibility(),
                    v.dist_sq_to(listener_pos),
                    v.priority,
                );
            }
        }
        for (i, virt) in self.virtual_voices.iter().enumerate() {
            if virt.active && virt.concurrency_group == Some(group_id) {
                consider(
                    &mut best,
                    Candidate::Virtual(i),
                    virt.birth_frame,
                    virt.audibility,
                    virt.dist_sq_to(listener_pos),
                    virt.priority,
                );
            }
        }

        let Some((victim, _, v_aud, v_dist, v_prio)) = best else {
            return false;
        };

        // Check whether the incoming voice is allowed to displace the selected victim.
        match cfg.rule {
            ConcurrencyRule::StopQuietest if incoming_aud <= v_aud => return false,
            ConcurrencyRule::StopFarthest if incoming_dist_sq >= v_dist => return false,
            ConcurrencyRule::StopLowestPriority if params.priority < v_prio => return false,
            _ => {}
        }

        match victim {
            Candidate::Real(idx) => {
                // Evict real voice cleanly (retire, never virtualize back into the same full group).
                self.force_retire_real_slot(idx, params.voice_id)
            }
            Candidate::Virtual(v_idx) => {
                let stolen_id = self.virtual_voices[v_idx].id;
                self.retire_virtual_slot(v_idx);
                let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
                    voice_id: stolen_id,
                    by_voice_id: params.voice_id,
                    mixer_frame: self.mixer_frame,
                });
                true
            }
        }
    }

    /// Evicts a real slot due to voice stealing: if the victim is virtualizable and a free virtual
    /// slot exists, demotes it to virtual so it resumes later; otherwise retires it off-thread.
    fn evict_real_slot(&mut self, idx: usize, by_voice_id: VoiceId) -> bool {
        let stolen_id = self.voices[idx].id;
        let stolen_bus = self.voices[idx].bus;
        let stolen_last = self.voices[idx].last_output;

        if self.voices[idx].is_virtualizable()
            && let Some(v_idx) = self
                .virtual_voices
                .iter()
                .position(VirtualVoiceSlot::is_free)
        {
            let listener = self.listener;
            let doppler = self.doppler;
            self.voices[idx].demote_into_virtual(
                &mut self.virtual_voices[v_idx],
                &listener,
                &doppler,
            );
            self.trigger_declick(stolen_bus, stolen_last);
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: stolen_id,
                mixer_frame: self.mixer_frame,
            });
            let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
                voice_id: stolen_id,
                by_voice_id,
                mixer_frame: self.mixer_frame,
            });
            return true;
        }
        self.force_retire_real_slot(idx, by_voice_id)
    }

    /// Retires a real slot completely (with declick tail) and emits `VoiceStolen`.
    fn force_retire_real_slot(&mut self, idx: usize, by_voice_id: VoiceId) -> bool {
        let mut old_source = std::mem::replace(&mut self.voices[idx].source, VoiceSource::Empty);
        if !Self::try_retire_source(&mut self.retire_tx, &mut old_source) {
            self.voices[idx].source = old_source;
            return false;
        }
        let stolen_id = self.voices[idx].id;
        let stolen_bus = self.voices[idx].bus;
        let stolen_last = self.voices[idx].last_output;
        self.voices[idx].lifecycle = VoiceLifecycle::Free;
        self.trigger_declick(stolen_bus, stolen_last);
        let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
            voice_id: stolen_id,
            by_voice_id,
            mixer_frame: self.mixer_frame,
        });
        true
    }

    fn trigger_declick(
        &mut self,
        bus: BusId,
        last_output: [f32; crate::spatial::MAX_OUTPUT_CHANNELS],
    ) {
        let tail_idx = self.declick_next % MAX_DECLICK_TAILS;
        self.declick_next = self.declick_next.wrapping_add(1);
        self.declick_tails[tail_idx].trigger(
            bus,
            last_output,
            DEFAULT_STEAL_DECLICK_FRAMES.min(self.smooth_frames),
        );
    }

    fn start_voice(
        &mut self,
        params: PlayParams,
        mut source: VoiceSource,
        source_rate: u32,
        source_channels: u16,
    ) {
        let (incoming_aud, incoming_dist_sq) = self.evaluate_initial_audibility_and_dist(&params);

        // 0. Enforce concurrency group limits before allocating any voice slot.
        if !self.enforce_concurrency(&params, incoming_aud, incoming_dist_sq) {
            let _ = Self::try_retire_source(&mut self.retire_tx, &mut source);
            let _ = self.event_tx.try_push(AudioEvent::VoiceRejected {
                voice_id: params.voice_id,
                mixer_frame: self.mixer_frame,
            });
            return;
        }

        let can_virtualize = params.effective_virtualize_mode() != VirtualizeMode::Disabled
            && params.loop_region.is_some()
            && matches!(source, VoiceSource::Memory(_));

        // 1. If looping and currently silent/out-of-range, start directly in a virtual slot.
        if can_virtualize
            && self.virtualize_threshold > 0.0
            && incoming_aud < self.virtualize_threshold
            && let Some(v_idx) = self
                .virtual_voices
                .iter()
                .position(VirtualVoiceSlot::is_free)
        {
            let vid = params.voice_id;
            self.virtual_voices[v_idx].init_from_params(
                params,
                source,
                source_rate,
                source_channels,
                self.mixer_frame,
                &self.listener,
                &self.doppler,
            );
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: vid,
                mixer_frame: self.mixer_frame,
            });
            return;
        }

        // 2. Prefer a free real slot.
        if let Some(slot_idx) = self
            .voices
            .iter()
            .position(|v| v.lifecycle == VoiceLifecycle::Free)
        {
            self.voices[slot_idx].start(
                params,
                source,
                source_rate,
                source_channels,
                self.mixer_frame,
                &self.listener,
                &self.doppler,
                self.config.layout,
            );
            return;
        }

        // 3. Select steal victim among real slots (priority <= incoming).
        if let Some(idx) = self.select_steal_victim(params.priority) {
            if self.evict_real_slot(idx, params.voice_id) {
                self.voices[idx].start(
                    params,
                    source,
                    source_rate,
                    source_channels,
                    self.mixer_frame,
                    &self.listener,
                    &self.doppler,
                    self.config.layout,
                );
                return;
            }
        } else if can_virtualize
            && let Some(v_idx) = self
                .virtual_voices
                .iter()
                .position(VirtualVoiceSlot::is_free)
        {
            // All real slots hold strictly higher-priority voices, but this looping voice can wait
            // virtually until a slot opens!
            let vid = params.voice_id;
            self.virtual_voices[v_idx].init_from_params(
                params,
                source,
                source_rate,
                source_channels,
                self.mixer_frame,
                &self.listener,
                &self.doppler,
            );
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: vid,
                mixer_frame: self.mixer_frame,
            });
            return;
        }

        // 4. Reject cleanly without dropping on the RT thread.
        let _ = Self::try_retire_source(&mut self.retire_tx, &mut source);
        let _ = self.event_tx.try_push(AudioEvent::VoiceRejected {
            voice_id: params.voice_id,
            mixer_frame: self.mixer_frame,
        });
    }

    fn select_steal_victim(&self, incoming_priority: VoicePriority) -> Option<usize> {
        let mut best_idx: Option<usize> = None;
        for (i, v) in self.voices.iter().enumerate() {
            if !matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) {
                continue;
            }
            if v.priority > incoming_priority {
                continue;
            }
            let replace = match best_idx {
                None => true,
                Some(bi) => {
                    let b = &self.voices[bi];
                    let v_fading = matches!(
                        v.lifecycle,
                        VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
                    );
                    let b_fading = matches!(
                        b.lifecycle,
                        VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
                    );
                    if v_fading != b_fading {
                        v_fading
                    } else if v.priority != b.priority {
                        v.priority < b.priority
                    } else {
                        match self.config.steal_policy {
                            StealPolicy::LowestPriorityThenQuietest => {
                                v.current_audibility() < b.current_audibility()
                            }
                            StealPolicy::LowestPriorityThenOldest => v.birth_frame < b.birth_frame,
                        }
                    }
                }
            };
            if replace {
                best_idx = Some(i);
            }
        }
        best_idx
    }
}

/// Safely borrows two distinct submix nodes simultaneously without `unsafe`.
fn borrow_two_nodes<T>(nodes: &mut [T], a: usize, b: usize) -> (&mut T, &mut T) {
    assert_ne!(a, b, "cannot borrow the same submix node twice");
    if a < b {
        let (left, right) = nodes.split_at_mut(b);
        (&mut left[a], &mut right[0])
    } else {
        let (left, right) = nodes.split_at_mut(a);
        (&mut right[0], &mut left[b])
    }
}
