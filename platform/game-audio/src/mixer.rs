//! Real-time lock-free game audio mixer.
//!
//! # Real-time guarantee
//! [`Mixer::render_block`] NEVER allocates heap memory, NEVER deallocates heap memory, NEVER
//! locks a mutex, NEVER touches the filesystem, and NEVER blocks. All buffers, voices (>= 128),
//! resampler tables, bus strips, reverb delay lines, and limiter lookahead rings are allocated
//! once inside [`Mixer::new`]. Finished sounds and streams are moved into the lock-free
//! `retire_tx` queue to be dropped on the game/control thread.

use crate::command::{AudioEvent, Command, RetiredResource};
use crate::effects::{
    BusId, BusStrip, DEFAULT_SMOOTH_MS, DuckingConfig, FdnReverb, LimiterConfig, LookaheadLimiter,
    ReverbParams, SidechainDucker,
};
use crate::queue::{QueueConsumer, QueueProducer};
use crate::resampler::SincTable;
use crate::spatial::{DopplerConfig, Listener, SpeakerLayout};
use crate::voice::{
    DeclickTail, PlayParams, StealPolicy, VoiceId, VoiceLifecycle, VoiceSlot, VoiceSource,
};

/// Minimum number of voices guaranteed by the mixer.
pub const MIN_VOICES: usize = 128;
/// Number of pre-allocated declick fade-out tails for stolen voices.
const MAX_DECLICK_TAILS: usize = 32;
/// Default stolen-voice micro-fade length in frames (~2.7 ms at 48 kHz).
const DEFAULT_STEAL_DECLICK_FRAMES: u32 = 128;

/// Static configuration for constructing a [`Mixer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixerConfig {
    /// Output sample rate in Hz (default `48_000`).
    pub sample_rate: u32,
    /// Output speaker layout (`Stereo`, `Surround51`, or `Surround71`).
    pub layout: SpeakerLayout,
    /// Number of simultaneous voice slots (clamped to at least `128`).
    pub max_voices: usize,
    /// Maximum frames rendered per internal sub-block (pre-allocates bus scratch buffers).
    pub max_block_frames: usize,
    /// Voice-stealing tie-break policy when all slots are active.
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
}

impl Default for MixerConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            layout: SpeakerLayout::Stereo,
            max_voices: MIN_VOICES,
            max_block_frames: 1_024,
            steal_policy: StealPolicy::LowestPriorityThenQuietest,
            doppler: DopplerConfig::default(),
            ducking: DuckingConfig::default(),
            reverb: ReverbParams::default(),
            limiter: LimiterConfig::default(),
            smooth_frames: None,
        }
    }
}

/// Real-time audio mixer running on the audio callback thread (or driven synchronously offline).
pub struct Mixer {
    config: MixerConfig,
    channels: usize,
    smooth_frames: u32,
    mixer_frame: u64,
    listener: Listener,
    doppler: DopplerConfig,
    sinc_table: SincTable,
    voices: Box<[VoiceSlot]>,
    declick_tails: [DeclickTail; MAX_DECLICK_TAILS],
    declick_next: usize,
    buses: [BusStrip; BusId::COUNT],
    bus_buffers: [Box<[f32]>; BusId::COUNT],
    reverb_send_buf: Box<[f32]>,
    ducker: SidechainDucker,
    reverb: FdnReverb,
    limiter: LookaheadLimiter,
    cmd_rx: QueueConsumer<Command>,
    retire_tx: QueueProducer<RetiredResource>,
    event_tx: QueueProducer<AudioEvent>,
}

impl Mixer {
    /// Allocates all mixer DSP state and scratch buffers upfront.
    #[must_use]
    pub fn new(
        mut config: MixerConfig,
        cmd_rx: QueueConsumer<Command>,
        retire_tx: QueueProducer<RetiredResource>,
        event_tx: QueueProducer<AudioEvent>,
    ) -> Self {
        config.sample_rate = config.sample_rate.max(8_000);
        config.max_voices = config.max_voices.max(MIN_VOICES);
        config.max_block_frames = config.max_block_frames.clamp(64, 8_192);

        let channels = config.layout.channels();
        let smooth_frames = config.smooth_frames.unwrap_or_else(|| {
            ((f64::from(DEFAULT_SMOOTH_MS) * 1e-3 * f64::from(config.sample_rate)).round() as u32)
                .max(64)
        });

        let voices: Vec<VoiceSlot> = (0..config.max_voices)
            .map(|_| VoiceSlot::new(config.sample_rate, smooth_frames))
            .collect();
        let buses = std::array::from_fn(|_| BusStrip::new(config.sample_rate));
        let bus_buffers = std::array::from_fn(|_| {
            vec![0.0_f32; config.max_block_frames * channels].into_boxed_slice()
        });
        let reverb_send_buf = vec![0.0_f32; config.max_block_frames * 2].into_boxed_slice();

        Self {
            config,
            channels,
            smooth_frames,
            mixer_frame: 0,
            listener: Listener::default(),
            doppler: config.doppler,
            sinc_table: SincTable::new(),
            voices: voices.into_boxed_slice(),
            declick_tails: [DeclickTail::empty(); MAX_DECLICK_TAILS],
            declick_next: 0,
            buses,
            bus_buffers,
            reverb_send_buf,
            ducker: SidechainDucker::new(config.sample_rate, config.ducking),
            reverb: FdnReverb::new(config.sample_rate, config.reverb),
            limiter: LookaheadLimiter::new(config.sample_rate, channels, config.limiter),
            cmd_rx,
            retire_tx,
            event_tx,
        }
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
    pub fn active_voice_count(&self) -> usize {
        self.voices
            .iter()
            .filter(|v| {
                matches!(
                    v.lifecycle,
                    VoiceLifecycle::Active | VoiceLifecycle::Stopping
                )
            })
            .count()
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

        // 1. Flush any previously finished voices into the lock-free retire queue.
        self.flush_pending_retirements();

        // 2. Drain all pending lock-free commands.
        while let Some(cmd) = self.cmd_rx.try_pop() {
            self.apply_command(cmd);
        }

        // 3. Clear per-bus accumulation buffers and stereo reverb send buffer.
        for buf in &mut self.bus_buffers {
            buf[..sample_count].fill(0.0);
        }
        self.reverb_send_buf[..frames * 2].fill(0.0);

        // 4. Mix all active voices into their target bus buffers.
        let block_start = self.mixer_frame;
        let sinc = &self.sinc_table;
        let bus_buffers = &mut self.bus_buffers;
        let reverb_send = &mut self.reverb_send_buf;
        let event_tx = &mut self.event_tx;

        for voice in self.voices.iter_mut() {
            if !matches!(
                voice.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping
            ) {
                continue;
            }
            let bus_idx = voice.bus.index();
            let finished = voice.render_into(
                sinc,
                block_start,
                ch,
                frames,
                &mut bus_buffers[bus_idx][..sample_count],
                &mut reverb_send[..frames * 2],
                |voice_id, marker_id, mixer_frame| {
                    let _ = event_tx.try_push(AudioEvent::MarkerPassed {
                        voice_id,
                        marker_id,
                        mixer_frame,
                    });
                },
            );
            if finished {
                let _ = event_tx.try_push(AudioEvent::VoiceFinished {
                    voice_id: voice.id,
                    mixer_frame: block_start + frames as u64,
                });
            }
        }

        // 5. Mix any stolen-voice micro-fade declick tails into their original buses.
        for tail in &mut self.declick_tails {
            if tail.active {
                let bus_idx = tail.bus.index();
                tail.mix_into(&mut self.bus_buffers[bus_idx][..sample_count], ch, frames);
            }
        }

        // 6. Retire voices that finished during this block (never drops on RT thread).
        self.flush_pending_retirements();

        // 7. Process sub-buses (LPF, smoothed volume, smoothed mute, bus reverb sends).
        for bus_id in BusId::SUB_BUSES {
            let idx = bus_id.index();
            self.buses[idx].process_in_place(
                &mut self.bus_buffers[idx][..sample_count],
                ch,
                frames,
                Some(&mut self.reverb_send_buf[..frames * 2]),
            );
        }

        // 8. Side-chain ducking of Music bus under Voice bus.
        {
            let (music_slice, voice_slice) =
                borrow_two_buses(&mut self.bus_buffers, BusId::Music, BusId::Voice);
            self.ducker.process(
                &voice_slice[..sample_count],
                &mut music_slice[..sample_count],
                ch,
                frames,
            );
        }

        // 9. Sum sub-buses into Master bus.
        for bus_id in BusId::SUB_BUSES {
            let (master_buf, sub_buf) =
                borrow_two_buses(&mut self.bus_buffers, BusId::Master, bus_id);
            for i in 0..sample_count {
                master_buf[i] += sub_buf[i];
            }
        }

        // 10. Process shared FDN reverb and add wet return into Master bus.
        let master_idx = BusId::Master.index();
        self.reverb.process_add(
            &self.reverb_send_buf[..frames * 2],
            &mut self.bus_buffers[master_idx][..sample_count],
            ch,
            frames,
        );

        // 11. Process Master bus strip (LPF, volume, mute).
        self.buses[master_idx].process_in_place(
            &mut self.bus_buffers[master_idx][..sample_count],
            ch,
            frames,
            None,
        );

        // 12. Brick-wall lookahead limiter on Master bus.
        self.limiter
            .process_in_place(&mut self.bus_buffers[master_idx][..sample_count], frames);

        // 13. Copy Master bus into caller's output slice and advance sample clock.
        out[..sample_count].copy_from_slice(&self.bus_buffers[master_idx][..sample_count]);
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
                }
            }
            Command::StopAll { fade_frames } => {
                for voice in self.voices.iter_mut() {
                    if matches!(
                        voice.lifecycle,
                        VoiceLifecycle::Active | VoiceLifecycle::Stopping
                    ) {
                        voice.begin_stop(fade_frames);
                    }
                }
            }
            Command::SetVoiceGain {
                voice_id,
                gain,
                fade_frames,
            } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_user_gain(gain, fade_frames);
                }
            }
            Command::SetVoicePitch { voice_id, pitch } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_user_pitch(pitch);
                }
            }
            Command::SetVoiceSpatial { voice_id, spatial } => {
                let listener = self.listener;
                let doppler = self.doppler;
                let layout = self.config.layout;
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.spatial = Some(spatial);
                    voice.update_spatial(&listener, &doppler, layout);
                }
            }
            Command::SetVoiceOcclusion {
                voice_id,
                occlusion,
            } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_occlusion(occlusion);
                }
            }
            Command::SetVoiceReverbSend { voice_id, send } => {
                if let Some(voice) = self.find_voice_mut(voice_id) {
                    voice.set_reverb_send(send);
                }
            }
            Command::SetListener(listener) => {
                self.listener = listener;
                let doppler = self.doppler;
                let layout = self.config.layout;
                for voice in self.voices.iter_mut() {
                    if matches!(
                        voice.lifecycle,
                        VoiceLifecycle::Active | VoiceLifecycle::Stopping
                    ) {
                        voice.update_spatial(&listener, &doppler, layout);
                    }
                }
            }
            Command::SetDoppler(doppler) => {
                self.doppler = doppler;
                let listener = self.listener;
                let layout = self.config.layout;
                for voice in self.voices.iter_mut() {
                    if matches!(
                        voice.lifecycle,
                        VoiceLifecycle::Active | VoiceLifecycle::Stopping
                    ) {
                        voice.update_spatial(&listener, &doppler, layout);
                    }
                }
            }
            Command::SetBusVolume {
                bus,
                volume,
                fade_frames,
            } => {
                self.buses[bus.index()].set_volume(volume, fade_frames);
            }
            Command::SetBusMute {
                bus,
                muted,
                fade_frames,
            } => {
                self.buses[bus.index()].set_mute(muted, fade_frames);
            }
            Command::SetBusLowPass { bus, cutoff_hz } => {
                self.buses[bus.index()].set_low_pass(cutoff_hz);
            }
            Command::SetBusReverbSend { bus, send } => {
                self.buses[bus.index()].set_reverb_send(send, None);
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

    fn find_voice_mut(&mut self, id: VoiceId) -> Option<&mut VoiceSlot> {
        self.voices.iter_mut().find(|v| {
            v.id == id
                && matches!(
                    v.lifecycle,
                    VoiceLifecycle::Active | VoiceLifecycle::Stopping
                )
        })
    }

    fn start_voice(
        &mut self,
        params: PlayParams,
        mut source: VoiceSource,
        source_rate: u32,
        source_channels: u16,
    ) {
        // 1. Prefer a free slot.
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

        // 2. Select steal victim (preferring already-stopping voices, then lowest priority <= new).
        let victim_idx = self.select_steal_victim(params.priority);
        if let Some(idx) = victim_idx {
            // Retire victim's owned resource lock-free first; only steal if retire queue has room.
            let mut old_source =
                std::mem::replace(&mut self.voices[idx].source, VoiceSource::Empty);
            if !Self::try_retire_source(&mut self.retire_tx, &mut old_source) {
                // Retire queue is temporarily full: restore victim and reject incoming without dropping on RT thread!
                self.voices[idx].source = old_source;
                let _ = Self::try_retire_source(&mut self.retire_tx, &mut source);
                let _ = self.event_tx.try_push(AudioEvent::VoiceRejected {
                    voice_id: params.voice_id,
                    mixer_frame: self.mixer_frame,
                });
                return;
            }

            let stolen_id = self.voices[idx].id;
            let stolen_bus = self.voices[idx].bus;
            let stolen_last = self.voices[idx].last_output;
            let tail_idx = self.declick_next % MAX_DECLICK_TAILS;
            self.declick_next = self.declick_next.wrapping_add(1);
            self.declick_tails[tail_idx].trigger(
                stolen_bus,
                stolen_last,
                DEFAULT_STEAL_DECLICK_FRAMES.min(self.smooth_frames),
            );

            let _ = self.event_tx.try_push(AudioEvent::VoiceStolen {
                voice_id: stolen_id,
                by_voice_id: params.voice_id,
                mixer_frame: self.mixer_frame,
            });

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

        // 3. No stealable victim (all slots hold strictly higher-priority voices): reject cleanly.
        let _ = Self::try_retire_source(&mut self.retire_tx, &mut source);
        let _ = self.event_tx.try_push(AudioEvent::VoiceRejected {
            voice_id: params.voice_id,
            mixer_frame: self.mixer_frame,
        });
    }

    fn select_steal_victim(&self, incoming_priority: crate::voice::VoicePriority) -> Option<usize> {
        let mut best_idx: Option<usize> = None;
        for (i, v) in self.voices.iter().enumerate() {
            if !matches!(
                v.lifecycle,
                VoiceLifecycle::Active | VoiceLifecycle::Stopping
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
                    // Prefer stealing voices already fading out, then strictly lower priority,
                    // then tie-break according to steal_policy.
                    let v_stopping = v.lifecycle == VoiceLifecycle::Stopping;
                    let b_stopping = b.lifecycle == VoiceLifecycle::Stopping;
                    if v_stopping != b_stopping {
                        v_stopping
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

/// Safely borrows two distinct bus buffers simultaneously without `unsafe`.
fn borrow_two_buses(
    buffers: &mut [Box<[f32]>; BusId::COUNT],
    a: BusId,
    b: BusId,
) -> (&mut [f32], &mut [f32]) {
    let ia = a.index();
    let ib = b.index();
    assert_ne!(ia, ib, "cannot borrow the same bus twice");
    if ia < ib {
        let (left, right) = buffers.split_at_mut(ib);
        (&mut left[ia], &mut right[0])
    } else {
        let (left, right) = buffers.split_at_mut(ia);
        (&mut right[0], &mut left[ib])
    }
}
