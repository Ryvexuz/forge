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
use crate::convolver::{ConvolutionReverbConfig, DualZoneConvolver};
use crate::effects::{
    BusId, DEFAULT_SMOOTH_MS, DuckingConfig, FdnReverb, HdrConfig, HdrWindow, LimiterConfig,
    LookaheadLimiter, ReverbParams, SidechainDucker,
};
use crate::error::AudioError;
use crate::hrtf::HrtfDataset;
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
/// Required target-audibility margin before a same-priority virtual voice replaces an active
/// real voice (~1.2 dB), preventing oscillation when > `max_voices` sources are audible.
const PROMOTE_SWAP_MARGIN: f32 = 1.15;
/// Maximum real<->virtual priority/audibility swaps performed in a single sub-block (strictly
/// below `MAX_DECLICK_TAILS` so declick tails never overrun and event/CPU budgets stay bounded).
const MAX_PROMOTE_SWAPS_PER_BLOCK: usize = 8;
/// Maximum waiting virtual voices promoted into free real slots in a single sub-block.
const MAX_FREE_PROMOTES_PER_BLOCK: usize = 32;
/// Fixed pre-allocated holding capacity for retired resources when `retire_tx` is temporarily full.
const RETIRE_HOLD_CAP: usize = 32;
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
    /// Optional dual-zone partitioned FFT convolution reverb pre-allocated upfront (`None` leaves
    /// only the lightweight FDN reverb enabled).
    pub convolution_reverb: Option<ConvolutionReverbConfig>,
    /// Master brick-wall limiter settings.
    pub limiter: LimiterConfig,
    /// HDR loudness window settings (disabled by default).
    pub hdr: HdrConfig,
    /// Optional override for default click-free gain/stop smoothing ramp length in frames.
    pub smooth_frames: Option<u32>,
    /// Forces the portable scalar resampler path instead of runtime-detected AVX2+FMA.
    pub force_scalar_resampler: bool,
    /// Optional custom acyclic submix graph (`None` uses the default five-bus layout).
    pub submix_graph: Option<SubmixGraphDesc>,
    /// Initial mixer sample clock frame (default `0`; useful for starting offline renders at an
    /// arbitrary timeline offset).
    pub initial_frame: u64,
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
            convolution_reverb: None,
            limiter: LimiterConfig::default(),
            hdr: HdrConfig::default(),
            smooth_frames: None,
            force_scalar_resampler: false,
            submix_graph: None,
            initial_frame: 0,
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
    /// The loudest sample since [`Self::take_peak`].
    peak: f32,
    listener: Listener,
    doppler: DopplerConfig,
    sinc_table: SincTable,
    hrtf_dataset: HrtfDataset,
    voices: Box<[VoiceSlot]>,
    virtual_voices: Box<[VirtualVoiceSlot]>,
    virtual_active_count: usize,
    has_pending_retire: bool,
    hdr_was_enabled: bool,
    concurrency: ConcurrencyTable,
    declick_tails: [DeclickTail; MAX_DECLICK_TAILS],
    declick_next: usize,
    submix: SubmixRuntime,
    reverb_send_buf: Box<[f32]>,
    ducker: SidechainDucker,
    reverb: FdnReverb,
    convolver: Option<DualZoneConvolver>,
    hdr: HdrWindow,
    limiter: LookaheadLimiter,
    cmd_rx: QueueConsumer<Command>,
    retire_tx: QueueProducer<RetiredResource>,
    retire_hold: Box<[Option<RetiredResource>]>,
    retire_hold_count: usize,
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
        let retire_hold: Vec<Option<RetiredResource>> =
            (0..RETIRE_HOLD_CAP).map(|_| None).collect();
        let sinc_table = SincTable::new_with_simd(!config.force_scalar_resampler);
        let hrtf_dataset = HrtfDataset::default_sadie2_kemar(config.sample_rate);
        let convolver = config
            .convolution_reverb
            .map(|c| DualZoneConvolver::new(config.sample_rate, config.max_block_frames, c));

        Ok(Self {
            channels,
            smooth_frames,
            virtualize_threshold,
            mixer_frame: config.initial_frame,
            peak: 0.0,
            listener: Listener::default(),
            doppler: config.doppler,
            sinc_table,
            hrtf_dataset,
            voices: voices.into_boxed_slice(),
            virtual_voices: virtual_voices.into_boxed_slice(),
            virtual_active_count: 0,
            has_pending_retire: false,
            hdr_was_enabled: config.hdr.enabled,
            concurrency: ConcurrencyTable::default(),
            declick_tails: [DeclickTail::empty(); MAX_DECLICK_TAILS],
            declick_next: 0,
            submix,
            reverb_send_buf,
            ducker: SidechainDucker::new(config.sample_rate, config.ducking),
            reverb: FdnReverb::new(config.sample_rate, config.reverb),
            convolver,
            hdr: HdrWindow::new(config.sample_rate, config.hdr),
            limiter: LookaheadLimiter::new(config.sample_rate, channels, config.limiter),
            cmd_rx,
            retire_tx,
            retire_hold: retire_hold.into_boxed_slice(),
            retire_hold_count: 0,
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

    /// The loudest sample of the output since the last time someone asked, for level meters.
    pub fn take_peak(&mut self) -> f32 {
        std::mem::take(&mut self.peak)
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
        let samples = out[..rendered * ch].iter();
        self.peak = samples.fold(self.peak, |peak, sample| peak.max(sample.abs()));
        rendered
    }

    fn render_subblock(&mut self, out: &mut [f32], frames: usize) {
        let ch = self.channels;
        let sample_count = frames * ch;
        let bus_count = self.submix.nodes.len();

        // 1. Flush held and pending retired resources into the lock-free retire queue first.
        self.flush_pending_retirements();

        // 2. Drain pending lock-free commands, reserving retire capacity before accepting any
        //    resource-owning play command so the audio thread NEVER drops an Arc or stream.
        while let Some(cmd_ref) = self.cmd_rx.peek() {
            if cmd_ref.carries_resource() && self.available_retire_capacity() < 2 {
                break;
            }
            let Some(cmd) = self.cmd_rx.try_pop() else {
                break;
            };
            self.apply_command(cmd);
        }

        // 2b. Reconcile real and virtual voice pools (bounded free-slot promotions and capped
        //     priority/audibility swaps using target audibility + margin).
        self.reconcile_virtual_voices();

        // 3. Clear per-bus accumulation buffers and stereo reverb send buffer.
        for node in self.submix.nodes.iter_mut() {
            node.buffer[..sample_count].fill(0.0);
        }
        self.reverb_send_buf[..frames * 2].fill(0.0);

        // 4. Advance virtual voices in O(1) per voice without running DSP.
        let block_start = self.mixer_frame;
        if self.virtual_active_count > 0 {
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

        // 4b. Evaluate HDR loudness window across active real voices and update per-voice
        //     smoothed HDR gain (no allocation, O(voices)).
        if self.hdr.is_enabled() {
            self.hdr_was_enabled = true;
            let mut max_db = f32::NEG_INFINITY;
            for voice in self.voices.iter() {
                if voice.lifecycle == VoiceLifecycle::Active {
                    let db = voice.effective_hdr_db();
                    if db > max_db {
                        max_db = db;
                    }
                }
            }
            self.hdr.update_block(max_db, frames);
            let ramp = self.smooth_frames.min(frames.max(64) as u32);
            for voice in self.voices.iter_mut() {
                if matches!(
                    voice.lifecycle,
                    VoiceLifecycle::Active
                        | VoiceLifecycle::Stopping
                        | VoiceLifecycle::Virtualizing
                ) {
                    let g = self.hdr.voice_gain_linear(voice.effective_hdr_db());
                    voice.set_hdr_gain(g, ramp);
                }
            }
        } else if self.hdr_was_enabled {
            self.hdr_was_enabled = false;
            let ramp = self.smooth_frames.min(frames.max(64) as u32);
            for voice in self.voices.iter_mut() {
                if voice.lifecycle != VoiceLifecycle::Free {
                    voice.set_hdr_gain(1.0, ramp);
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
                        self.has_pending_retire = true;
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

        // 7. Retire voices that finished during this block (never drops on RT thread), then
        //    immediately give newly freed real slots to the most deserving waiting virtual voices.
        self.flush_pending_retirements();
        self.promote_waiting_into_free_slots();

        // 8. Evaluate the acyclic submix graph in topological order (leaves -> parents -> Master).
        let duck_sc_idx = BusId::VOICE.index();
        let duck_tgt_idx = BusId::MUSIC.index();
        let SubmixRuntime { nodes, topo_order } = &mut self.submix;

        for &idx in topo_order.iter() {
            if idx == BusId::MASTER.index() {
                // Sum shared FDN reverb and optional partitioned FFT convolution reverb into Master
                // before Master strip/effects/limiter.
                self.reverb.process_add(
                    &self.reverb_send_buf[..frames * 2],
                    &mut nodes[idx].buffer[..sample_count],
                    ch,
                    frames,
                );
                if let Some(ref mut conv) = self.convolver {
                    conv.process_add(
                        &self.reverb_send_buf[..frames * 2],
                        &mut nodes[idx].buffer[..sample_count],
                        ch,
                        frames,
                    );
                }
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
                for (d, &s) in dst_node.buffer[..sample_count]
                    .iter_mut()
                    .zip(&src_node.buffer[..sample_count])
                {
                    *d += s;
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

    #[inline]
    fn available_retire_capacity(&self) -> usize {
        self.retire_tx.free_slots()
            + self
                .retire_hold
                .len()
                .saturating_sub(self.retire_hold_count)
    }

    fn flush_pending_retirements(&mut self) {
        if !self.has_pending_retire && self.retire_hold_count == 0 {
            return;
        }
        if self.retire_hold_count > 0 {
            for slot in self.retire_hold.iter_mut() {
                let Some(item) = slot.take() else {
                    continue;
                };
                match self.retire_tx.try_push(item) {
                    Ok(()) => {
                        self.retire_hold_count -= 1;
                        if self.retire_hold_count == 0 {
                            break;
                        }
                    }
                    Err(item) => {
                        *slot = Some(item);
                        break;
                    }
                }
            }
        }
        if !self.has_pending_retire {
            return;
        }
        let mut still_pending = false;
        for voice in self.voices.iter_mut() {
            if voice.lifecycle != VoiceLifecycle::PendingRetire {
                continue;
            }
            if Self::try_retire_source(&mut self.retire_tx, &mut voice.source) {
                voice.lifecycle = VoiceLifecycle::Free;
            } else {
                still_pending = true;
            }
        }
        for virt in self.virtual_voices.iter_mut() {
            if !virt.pending_retire {
                continue;
            }
            if Self::try_retire_source(&mut self.retire_tx, &mut virt.source) {
                virt.pending_retire = false;
                virt.active = false;
            } else {
                still_pending = true;
            }
        }
        self.has_pending_retire = still_pending;
    }

    /// Moves `item` into `retire_tx`, falling back to `retire_hold` if `retire_tx` is full.
    fn retire_resource_or_hold(&mut self, item: RetiredResource) -> Result<(), RetiredResource> {
        let item = match self.retire_tx.try_push(item) {
            Ok(()) => return Ok(()),
            Err(returned) => returned,
        };
        if self.retire_hold_count >= self.retire_hold.len() {
            return Err(item);
        }
        for slot in self.retire_hold.iter_mut() {
            if slot.is_none() {
                *slot = Some(item);
                self.retire_hold_count += 1;
                return Ok(());
            }
        }
        Err(item)
    }

    /// Moves `source` into `retire_tx`, falling back to the fixed pre-allocated `retire_hold`
    /// array if `retire_tx` is full. Returns `false` only if both are full, leaving `source`
    /// intact (never drops on the audio thread).
    fn retire_source_or_hold(&mut self, source: &mut VoiceSource) -> bool {
        if Self::try_retire_source(&mut self.retire_tx, source) {
            return true;
        }
        let taken = std::mem::replace(source, VoiceSource::Empty);
        let item = match taken {
            VoiceSource::Empty => return true,
            VoiceSource::Memory(arc) => RetiredResource::Memory(arc),
            VoiceSource::Stream(stream) => {
                stream.signal_stop();
                RetiredResource::Stream(stream)
            }
        };
        match self.retire_resource_or_hold(item) {
            Ok(()) => true,
            Err(RetiredResource::Memory(arc)) => {
                *source = VoiceSource::Memory(arc);
                false
            }
            Err(RetiredResource::Stream(stream)) => {
                *source = VoiceSource::Stream(stream);
                false
            }
            Err(RetiredResource::ConvolutionIr(_)) => unreachable!(),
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
                    if voice.lifecycle == VoiceLifecycle::PendingRetire {
                        self.has_pending_retire = true;
                    }
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.retire_virtual_slot(v_idx);
                    let _ = self.event_tx.try_push(AudioEvent::VoiceFinished {
                        voice_id,
                        mixer_frame: self.mixer_frame,
                    });
                }
            }
            Command::StopVoiceAt {
                voice_id,
                stop_frame,
                fade_frames,
            } => {
                let now = self.mixer_frame;
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.schedule_stop(stop_frame, fade_frames, now);
                    if voice.lifecycle == VoiceLifecycle::PendingRetire {
                        self.has_pending_retire = true;
                    }
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.retire_virtual_slot(v_idx);
                    let _ = self.event_tx.try_push(AudioEvent::VoiceFinished {
                        voice_id,
                        mixer_frame: now,
                    });
                }
            }
            Command::StopAll { fade_frames } => {
                let mut any_pending = false;
                for voice in self.voices.iter_mut() {
                    if matches!(
                        voice.lifecycle,
                        VoiceLifecycle::Active
                            | VoiceLifecycle::Stopping
                            | VoiceLifecycle::Virtualizing
                    ) {
                        voice.begin_stop(fade_frames);
                        if voice.lifecycle == VoiceLifecycle::PendingRetire {
                            any_pending = true;
                        }
                    }
                }
                if any_pending {
                    self.has_pending_retire = true;
                }
                if self.virtual_active_count > 0 {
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
                    self.voices[idx].update_spatial(
                        &listener,
                        &doppler,
                        layout,
                        &self.hrtf_dataset,
                    );
                    self.check_real_voice_virtualize(idx);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.virtual_voices[v_idx].spatial = Some(spatial);
                    self.virtual_voices[v_idx].refresh_audibility(&listener, &doppler);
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
                }
            }
            Command::SetVoiceLowPass {
                voice_id,
                cutoff_hz,
            } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_user_low_pass(cutoff_hz);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.virtual_voices[v_idx].user_lpf_hz = cutoff_hz.filter(|hz| hz.is_finite());
                }
            }
            Command::SetVoiceModulation {
                voice_id,
                modulation,
            } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_modulation(modulation);
                } else if let Some(v_idx) = self.find_virtual_index(voice_id) {
                    self.virtual_voices[v_idx].modulation = modulation;
                }
            }
            Command::SetHdrConfig(hdr_cfg) => {
                self.hdr.set_config(hdr_cfg);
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
            Command::SetConvolutionIr { ir, blend_frames } => {
                let to_retire = if let Some(ref mut conv) = self.convolver {
                    conv.transition_to_ir(ir, blend_frames)
                } else {
                    ir
                };
                if let Some(old_ir) = to_retire {
                    let res = self.retire_resource_or_hold(RetiredResource::ConvolutionIr(old_ir));
                    debug_assert!(
                        res.is_ok(),
                        "retire capacity was reserved before popping SetConvolutionIr"
                    );
                }
            }
            Command::SetConvolutionSlotIr { slot, ir } => {
                let to_retire = if let Some(ref mut conv) = self.convolver {
                    conv.set_slot_ir(slot, ir)
                } else {
                    ir
                };
                if let Some(old_ir) = to_retire {
                    let res = self.retire_resource_or_hold(RetiredResource::ConvolutionIr(old_ir));
                    debug_assert!(
                        res.is_ok(),
                        "retire capacity was reserved before popping SetConvolutionSlotIr"
                    );
                }
            }
            Command::SetConvolutionBlend { mix, fade_frames } => {
                if let Some(ref mut conv) = self.convolver {
                    conv.set_zone_mix(mix, fade_frames);
                }
            }
            Command::SetConvolutionWetLevel { wet, fade_frames } => {
                if let Some(ref mut conv) = self.convolver {
                    conv.set_wet_level(wet, fade_frames);
                }
            }
            Command::SetLimiter(cfg) => {
                self.limiter.set_config(cfg);
            }
        }
    }

    fn refresh_all_spatial(&mut self) {
        let listener = self.listener;
        let basis = listener.basis();
        let doppler = self.doppler;
        let layout = self.config.layout;
        for idx in 0..self.voices.len() {
            if matches!(
                self.voices[idx].lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) {
                self.voices[idx].update_spatial_with_basis(
                    &listener,
                    basis,
                    &doppler,
                    layout,
                    &self.hrtf_dataset,
                );
                self.check_real_voice_virtualize(idx);
            }
        }
        if self.virtual_active_count > 0 {
            for virt in self.virtual_voices.iter_mut() {
                if virt.active {
                    virt.refresh_audibility(&listener, &doppler);
                }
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
            self.virtual_active_count += 1;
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

    /// Gives free real voice slots to the most deserving waiting virtual voices (highest priority,
    /// then loudest), bounded per block and completely allocation-free.
    fn promote_waiting_into_free_slots(&mut self) {
        if self.virtual_active_count == 0 {
            return;
        }
        let mut free_slots = [0usize; MAX_FREE_PROMOTES_PER_BLOCK];
        let mut free_count = 0usize;
        for (i, v) in self.voices.iter().enumerate() {
            if v.lifecycle == VoiceLifecycle::Free {
                free_slots[free_count] = i;
                free_count += 1;
                if free_count == MAX_FREE_PROMOTES_PER_BLOCK {
                    break;
                }
            }
        }
        if free_count == 0 {
            return;
        }

        let wake_threshold = self.virtualize_threshold * VIRTUALIZE_WAKE_HYSTERESIS;
        let mut best_virts = [(0usize, VoicePriority(0), 0.0_f32); MAX_FREE_PROMOTES_PER_BLOCK];
        let mut best_count = 0usize;

        for (v_idx, virt) in self.virtual_voices.iter().enumerate() {
            if !virt.active || virt.audibility < wake_threshold {
                continue;
            }
            let cand = (v_idx, virt.priority, virt.audibility);
            if best_count == free_count {
                let last = best_virts[best_count - 1];
                if cand.1 < last.1 || (cand.1 == last.1 && cand.2 <= last.2) {
                    continue;
                }
            }
            let mut pos = best_count.min(free_count - 1);
            if best_count < free_count {
                pos = best_count;
                best_count += 1;
            }
            while pos > 0 {
                let prev = best_virts[pos - 1];
                if cand.1 > prev.1 || (cand.1 == prev.1 && cand.2 > prev.2) {
                    best_virts[pos] = prev;
                    pos -= 1;
                } else {
                    break;
                }
            }
            best_virts[pos] = cand;
        }

        let listener = self.listener;
        let doppler = self.doppler;
        let layout = self.config.layout;
        let now = self.mixer_frame;

        for k in 0..best_count {
            let slot_idx = free_slots[k];
            let v_idx = best_virts[k].0;
            let vid = self.virtual_voices[v_idx].id;
            self.voices[slot_idx].realize_from_virtual(
                &mut self.virtual_voices[v_idx],
                now,
                &listener,
                &doppler,
                layout,
                &self.hrtf_dataset,
            );
            self.virtual_active_count -= 1;
            let _ = self.event_tx.try_push(AudioEvent::VoiceRealized {
                voice_id: vid,
                mixer_frame: now,
            });
        }
    }

    /// Reconciles real and virtual voice pools once per sub-block: first fills any free real
    /// slots, then executes at most `MAX_PROMOTE_SWAPS_PER_BLOCK` priority/audibility swaps using
    /// target audibility and a clear hysteresis margin (`PROMOTE_SWAP_MARGIN`).
    fn reconcile_virtual_voices(&mut self) {
        if self.virtual_active_count == 0 {
            return;
        }
        self.promote_waiting_into_free_slots();

        // If any real slot is still free, no waiting virtual voice needs to steal a real slot.
        if self
            .voices
            .iter()
            .any(|v| v.lifecycle == VoiceLifecycle::Free)
        {
            return;
        }

        // 1. Collect up to `MAX_PROMOTE_SWAPS_PER_BLOCK` weakest real voices (ascending order:
        //    fading-out/virtualizing first, then lowest priority, then lowest target audibility).
        let mut weakest =
            [(0usize, false, VoicePriority(255), f32::INFINITY); MAX_PROMOTE_SWAPS_PER_BLOCK];
        let mut weak_count = 0usize;

        let real_is_weaker =
            |a: (usize, bool, VoicePriority, f32), b: (usize, bool, VoicePriority, f32)| -> bool {
                if a.1 != b.1 {
                    a.1
                } else if a.2 != b.2 {
                    a.2 < b.2
                } else {
                    a.3 < b.3
                }
            };

        for (r_idx, v) in self.voices.iter().enumerate() {
            if !matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            ) {
                continue;
            }
            let fading = matches!(
                v.lifecycle,
                VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
            );
            let cand = (r_idx, fading, v.priority, v.effective_target_gain());
            if weak_count == MAX_PROMOTE_SWAPS_PER_BLOCK
                && !real_is_weaker(cand, weakest[weak_count - 1])
            {
                continue;
            }
            let mut pos = if weak_count < MAX_PROMOTE_SWAPS_PER_BLOCK {
                let p = weak_count;
                weak_count += 1;
                p
            } else {
                MAX_PROMOTE_SWAPS_PER_BLOCK - 1
            };
            while pos > 0 && real_is_weaker(cand, weakest[pos - 1]) {
                weakest[pos] = weakest[pos - 1];
                pos -= 1;
            }
            weakest[pos] = cand;
        }
        if weak_count == 0 {
            return;
        }

        let virt_beats_real = |v_prio: VoicePriority,
                               v_aud: f32,
                               r_fading: bool,
                               r_prio: VoicePriority,
                               r_aud: f32|
         -> bool {
            if r_fading {
                v_prio >= r_prio
            } else if v_prio != r_prio {
                v_prio > r_prio
            } else {
                v_aud > r_aud * PROMOTE_SWAP_MARGIN
            }
        };

        // 2. Collect up to `MAX_PROMOTE_SWAPS_PER_BLOCK` strongest eligible virtual voices that
        //    beat at least the single weakest real voice `weakest[0]`.
        let wake_threshold = self.virtualize_threshold * VIRTUALIZE_WAKE_HYSTERESIS;
        let (_, w0_fading, w0_prio, w0_aud) = weakest[0];
        let mut strongest = [(0usize, VoicePriority(0), 0.0_f32); MAX_PROMOTE_SWAPS_PER_BLOCK];
        let mut strong_count = 0usize;

        for (v_idx, virt) in self.virtual_voices.iter().enumerate() {
            if !virt.active || virt.audibility < wake_threshold {
                continue;
            }
            if !virt_beats_real(virt.priority, virt.audibility, w0_fading, w0_prio, w0_aud) {
                continue;
            }
            let cand = (v_idx, virt.priority, virt.audibility);
            if strong_count == MAX_PROMOTE_SWAPS_PER_BLOCK {
                let last = strongest[strong_count - 1];
                if cand.1 < last.1 || (cand.1 == last.1 && cand.2 <= last.2) {
                    continue;
                }
            }
            let mut pos = if strong_count < MAX_PROMOTE_SWAPS_PER_BLOCK {
                let p = strong_count;
                strong_count += 1;
                p
            } else {
                MAX_PROMOTE_SWAPS_PER_BLOCK - 1
            };
            while pos > 0 {
                let prev = strongest[pos - 1];
                if cand.1 > prev.1 || (cand.1 == prev.1 && cand.2 > prev.2) {
                    strongest[pos] = prev;
                    pos -= 1;
                } else {
                    break;
                }
            }
            strongest[pos] = cand;
        }
        if strong_count == 0 {
            return;
        }

        // 3. Execute paired swaps (strongest virtual <-> weakest real), capped at `MAX_PROMOTE_SWAPS_PER_BLOCK`.
        let pairs = weak_count.min(strong_count);
        for k in 0..pairs {
            let (r_idx, r_fading, r_prio, r_aud) = weakest[k];
            let (v_idx, v_prio, v_aud) = strongest[k];
            if !virt_beats_real(v_prio, v_aud, r_fading, r_prio, r_aud) {
                break;
            }
            self.swap_real_and_virtual(r_idx, v_idx);
        }
    }

    /// Promotes `v_idx` into `r_idx`, either swapping `r_idx` in-place into `v_idx` (when `r_idx`
    /// is virtualizable and NOT `Stopping`) or retiring `r_idx` off-thread.
    fn swap_real_and_virtual(&mut self, r_idx: usize, v_idx: usize) {
        let incoming_id = self.virtual_voices[v_idx].id;
        let listener = self.listener;
        let doppler = self.doppler;
        let layout = self.config.layout;
        let now = self.mixer_frame;

        if self.voices[r_idx].is_virtualizable() {
            // In-place swap: works even when the virtual voice pool is 100% occupied!
            let stolen_id = self.voices[r_idx].id;
            let stolen_bus = self.voices[r_idx].bus;
            let stolen_last = self.voices[r_idx].last_output;

            let mut incoming_virt = VirtualVoiceSlot::empty(self.config.sample_rate);
            std::mem::swap(&mut self.virtual_voices[v_idx], &mut incoming_virt);

            self.voices[r_idx].demote_into_virtual(
                &mut self.virtual_voices[v_idx],
                &listener,
                &doppler,
            );
            self.voices[r_idx].realize_from_virtual(
                &mut incoming_virt,
                now,
                &listener,
                &doppler,
                layout,
                &self.hrtf_dataset,
            );
            // `incoming_virt.source` was moved into `self.voices[r_idx]`; it holds `VoiceSource::Empty`.
            self.trigger_declick(stolen_bus, stolen_last);
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: stolen_id,
                mixer_frame: now,
            });
            let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
                voice_id: stolen_id,
                by_voice_id: incoming_id,
                mixer_frame: now,
            });
            let _ = self.event_tx.try_push(AudioEvent::VoiceRealized {
                voice_id: incoming_id,
                mixer_frame: now,
            });
            return;
        }

        // Real victim is `Stopping` or non-virtualizable: retire it cleanly (never demote).
        if self.force_retire_real_slot(r_idx, incoming_id) {
            self.voices[r_idx].realize_from_virtual(
                &mut self.virtual_voices[v_idx],
                now,
                &listener,
                &doppler,
                layout,
                &self.hrtf_dataset,
            );
            self.virtual_active_count -= 1;
            let _ = self.event_tx.try_push(AudioEvent::VoiceRealized {
                voice_id: incoming_id,
                mixer_frame: now,
            });
        }
    }

    fn retire_virtual_slot(&mut self, v_idx: usize) {
        let mut source =
            std::mem::replace(&mut self.virtual_voices[v_idx].source, VoiceSource::Empty);
        if self.virtual_voices[v_idx].active {
            self.virtual_voices[v_idx].active = false;
            self.virtual_active_count -= 1;
        }
        if !self.retire_source_or_hold(&mut source) {
            self.virtual_voices[v_idx].source = source;
            self.virtual_voices[v_idx].pending_retire = true;
            self.has_pending_retire = true;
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
        if self.virtual_active_count == 0 {
            return None;
        }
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

        // Count non-stopping real + virtual voices in this concurrency group.
        // Voices already in `VoiceLifecycle::Stopping` are excluded so long fade-outs never block
        // `RejectNew` or steal eviction targets from active sounds; they remain bounded by
        // `MixerConfig::max_voices`.
        let mut count: usize = 0;
        for v in self.voices.iter() {
            if matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Virtualizing
            ) && v.concurrency_group == Some(group_id)
            {
                count += 1;
            }
        }
        if self.virtual_active_count > 0 {
            for virt in self.virtual_voices.iter() {
                if virt.active && virt.concurrency_group == Some(group_id) {
                    count += 1;
                }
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
                VoiceLifecycle::Active | VoiceLifecycle::Virtualizing
            ) && v.concurrency_group == Some(group_id)
            {
                consider(
                    &mut best,
                    Candidate::Real(i),
                    v.birth_frame,
                    v.effective_target_gain(),
                    v.dist_sq_to(listener_pos),
                    v.priority,
                );
            }
        }
        if self.virtual_active_count > 0 {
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
            self.virtual_active_count += 1;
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

    /// Retires a real slot completely (with declick tail). Emits `VoiceFinished` when the slot
    /// was already `Stopping`, and `VoiceStolen` otherwise.
    fn force_retire_real_slot(&mut self, idx: usize, by_voice_id: VoiceId) -> bool {
        let mut old_source = std::mem::replace(&mut self.voices[idx].source, VoiceSource::Empty);
        if !self.retire_source_or_hold(&mut old_source) {
            self.voices[idx].source = old_source;
            return false;
        }
        let was_stopping = self.voices[idx].lifecycle == VoiceLifecycle::Stopping;
        let stolen_id = self.voices[idx].id;
        let stolen_bus = self.voices[idx].bus;
        let stolen_last = self.voices[idx].last_output;
        self.voices[idx].lifecycle = VoiceLifecycle::Free;
        self.trigger_declick(stolen_bus, stolen_last);
        if was_stopping {
            let _ = self.event_tx.try_push(AudioEvent::VoiceFinished {
                voice_id: stolen_id,
                mixer_frame: self.mixer_frame,
            });
        } else {
            let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
                voice_id: stolen_id,
                by_voice_id,
                mixer_frame: self.mixer_frame,
            });
        }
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
            let retired = self.retire_source_or_hold(&mut source);
            debug_assert!(
                retired,
                "retire capacity was reserved before popping Play command"
            );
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
            self.virtual_active_count += 1;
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
                &self.hrtf_dataset,
            );
            return;
        }

        // 3. Select steal victim among real slots (priority <= incoming).
        if let Some(idx) = self.select_steal_victim(params.priority) {
            // If an incoming virtualizable looping voice has the same priority as an active real
            // victim and is not louder than it, place the newcomer directly into a virtual slot
            // instead of churning a louder real voice out.
            if can_virtualize
                && self.voices[idx].lifecycle == VoiceLifecycle::Active
                && self.voices[idx].priority == params.priority
                && incoming_aud <= self.voices[idx].effective_target_gain()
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
                self.virtual_active_count += 1;
                let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                    voice_id: vid,
                    mixer_frame: self.mixer_frame,
                });
                return;
            }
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
                    &self.hrtf_dataset,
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
            self.virtual_active_count += 1;
            let _ = self.event_tx.try_push(AudioEvent::VoiceVirtualized {
                voice_id: vid,
                mixer_frame: self.mixer_frame,
            });
            return;
        }

        // 4. Reject cleanly without dropping on the RT thread.
        let retired = self.retire_source_or_hold(&mut source);
        debug_assert!(
            retired,
            "retire capacity was reserved before popping Play command"
        );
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
                                v.effective_target_gain() < b.effective_target_gain()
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
