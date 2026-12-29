//! Mixer voice state, priorities, voice stealing policies, virtual voices, marker crossing
//! detection, and click-free declick tails for stolen voices.

use std::sync::Arc;

use crate::concurrency::ConcurrencyGroupId;
use crate::decode::{MAX_MARKERS_PER_CLIP, SoundData};
use crate::effects::{BusId, SmoothBiquad, Smoother, VoiceModConfig, VoiceModState};
use crate::hrtf::{HrtfDataset, HrtfVoiceState};
use crate::resampler::{LoopRegion, SincTable};
use crate::spatial::{
    DistanceModel, DopplerConfig, Listener, ListenerOutputMode, MAX_OUTPUT_CHANNELS,
    OcclusionResult, Source3D, SpeakerLayout, center_gains, compute_doppler_ratio,
    evaluate_spatial, evaluate_spatial_with_basis,
};
use crate::stream::StreamVoiceSource;

/// Unique monotonic identifier assigned to each played voice instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceId(pub u64);

/// Voice priority (`0` = lowest, `128` = normal, `255` = highest / never stolen by lower priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VoicePriority(pub u8);

impl Default for VoicePriority {
    fn default() -> Self {
        Self(128)
    }
}

/// Strategy used when all real voice slots are busy and a new voice arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StealPolicy {
    /// Steal the lowest-priority voice (`<= new priority`), tie-breaking by lowest audibility.
    #[default]
    LowestPriorityThenQuietest,
    /// Steal the lowest-priority voice (`<= new priority`), tie-breaking by oldest playback age.
    LowestPriorityThenOldest,
}

/// Behavior when a sound becomes inaudible (out of range / zero gain) or loses a real voice slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VirtualizeMode {
    /// Never virtualize; the voice plays on a real slot until finished or stolen.
    #[default]
    Disabled,
    /// Move into a virtual voice slot that advances its exact playhead cursor without mixing DSP,
    /// seamlessly fading back into a real voice slot when audible again.
    PlayWhenSilent,
    /// Move into a virtual voice slot while silent, restarting from frame 0 (or `loop_start`)
    /// when audible again.
    RestartOnResume,
}

/// Compact `Copy` marker entry stored inside a voice slot (zero heap allocations on RT thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MarkerPoint {
    pub id: u32,
    pub frame: u64,
}

/// Parameters describing how a voice starts playing.
#[derive(Debug, Clone, Copy)]
pub struct PlayParams {
    pub voice_id: VoiceId,
    pub bus: BusId,
    pub priority: VoicePriority,
    /// Linear gain multiplier (`1.0` = unity).
    pub gain: f32,
    /// Pitch ratio (`1.0` = normal, `2.0` = +1 octave, `0.5` = -1 octave).
    pub pitch: f32,
    /// Sample-accurate mixer clock frame at which playback begins (`0` = immediately).
    pub start_frame: u64,
    /// Initial source sample cursor offset (used e.g. for musical matching-position transitions).
    pub start_offset_frames: u64,
    /// Optional seamless loop region `[start_frame, end_frame)`.
    pub loop_region: Option<LoopRegion>,
    /// Optional 3D spatial source configuration (`None` = 2D non-spatial).
    pub spatial: Option<Source3D>,
    /// Initial acoustic occlusion state.
    pub occlusion: OcclusionResult,
    /// Optional per-voice user low-pass filter cutoff frequency in Hz (combined with occlusion/cone).
    pub low_pass_hz: Option<f32>,
    /// Optional per-voice LFO and/or ADSR envelope modulation.
    pub modulation: VoiceModConfig,
    /// Perceived HDR loudness in dB relative to 0 dB normal sounds (used when [`crate::HdrConfig`] is enabled).
    pub hdr_loudness_db: f32,
    /// Per-voice wet reverb send (`0.0..=1.0`, added on top of bus reverb send).
    pub reverb_send: f32,
    /// Fade-in duration in mixer frames (`0` = immediate start from sample 0).
    pub fade_in_frames: u32,
    /// Optional concurrency group limiting simultaneous instances.
    pub concurrency_group: Option<ConcurrencyGroupId>,
    /// Optional virtualization policy (`None` defaults to `PlayWhenSilent` for looping voices
    /// and `Disabled` for one-shots).
    pub virtualize: Option<VirtualizeMode>,
    /// Fixed-capacity list of timeline markers to report when crossed.
    pub markers: [MarkerPoint; MAX_MARKERS_PER_CLIP],
    /// Number of valid entries in `markers`.
    pub marker_count: usize,
}

impl PlayParams {
    /// Creates default 2D playback parameters on `BusId::Effects` at unity gain and normal pitch.
    #[must_use]
    pub fn new(voice_id: VoiceId) -> Self {
        Self {
            voice_id,
            bus: BusId::Effects,
            priority: VoicePriority::default(),
            gain: 1.0,
            pitch: 1.0,
            start_frame: 0,
            start_offset_frames: 0,
            loop_region: None,
            spatial: None,
            occlusion: OcclusionResult::unobstructed(),
            low_pass_hz: None,
            modulation: VoiceModConfig::default(),
            hdr_loudness_db: 0.0,
            reverb_send: 0.0,
            fade_in_frames: 0,
            concurrency_group: None,
            virtualize: None,
            markers: [MarkerPoint::default(); MAX_MARKERS_PER_CLIP],
            marker_count: 0,
        }
    }

    /// Effective virtualization mode (`PlayWhenSilent` by default for looping sounds).
    #[must_use]
    pub const fn effective_virtualize_mode(&self) -> VirtualizeMode {
        match self.virtualize {
            Some(m) => m,
            None => {
                if self.loop_region.is_some() {
                    VirtualizeMode::PlayWhenSilent
                } else {
                    VirtualizeMode::Disabled
                }
            }
        }
    }

    /// Copies markers from a [`SoundData`] clip into this `PlayParams`.
    pub fn copy_markers_from(&mut self, data: &SoundData) {
        let count = data.markers().len().min(MAX_MARKERS_PER_CLIP);
        for (dst, src) in self.markers.iter_mut().take(count).zip(data.markers()) {
            *dst = MarkerPoint {
                id: src.id,
                frame: src.frame,
            };
        }
        self.marker_count = count;
    }
}

/// Active audio sample source held by a [`VoiceSlot`] or [`VirtualVoiceSlot`].
pub(crate) enum VoiceSource {
    Empty,
    Memory(Arc<SoundData>),
    Stream(Box<StreamVoiceSource>),
}

impl VoiceSource {
    pub fn total_frames(&self) -> usize {
        match self {
            Self::Memory(d) => d.frames(),
            Self::Stream(_) | Self::Empty => 0,
        }
    }
}

/// Lifecycle state of a real voice slot inside the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceLifecycle {
    Free,
    Active,
    Stopping,
    /// Fading smoothly to zero before moving into a virtual voice slot.
    Virtualizing,
    /// Finished playing, waiting to transfer its owned resource into the lock-free retire queue
    /// (guarantees `dealloc` never runs on the audio thread even if the retire queue is full).
    PendingRetire,
}

/// Outcome of rendering one real voice slot for a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderOutcome {
    Running,
    Finished,
    ReadyToVirtualize,
}

/// Short linear ramp-to-zero tail that prevents step clicks when a voice is stolen mid-wave.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DeclickTail {
    pub active: bool,
    pub bus: BusId,
    pub remaining: u32,
    pub total: u32,
    pub start_samples: [f32; MAX_OUTPUT_CHANNELS],
}

impl DeclickTail {
    pub const fn empty() -> Self {
        Self {
            active: false,
            bus: BusId::Effects,
            remaining: 0,
            total: 1,
            start_samples: [0.0; MAX_OUTPUT_CHANNELS],
        }
    }

    pub fn trigger(&mut self, bus: BusId, last_samples: [f32; MAX_OUTPUT_CHANNELS], frames: u32) {
        let f = frames.max(1);
        self.active = true;
        self.bus = bus;
        self.remaining = f;
        self.total = f;
        self.start_samples = last_samples;
    }

    pub fn mix_into(&mut self, bus_buf: &mut [f32], channels: usize, frames: usize) {
        if !self.active {
            return;
        }
        let inv_total = 1.0 / (self.total as f32);
        for frame in 0..frames {
            if self.remaining == 0 {
                self.active = false;
                break;
            }
            let w = (self.remaining as f32) * inv_total;
            let base = frame * channels;
            for c in 0..channels {
                bus_buf[base + c] += self.start_samples[c] * w;
            }
            self.remaining -= 1;
            if self.remaining == 0 {
                self.active = false;
            }
        }
    }
}

/// Pre-allocated virtual voice slot tracking playhead position for silent or out-of-range
/// looping sounds without consuming a real DSP mixing slot.
pub(crate) struct VirtualVoiceSlot {
    pub active: bool,
    pub pending_retire: bool,
    pub id: VoiceId,
    pub bus: BusId,
    pub priority: VoicePriority,
    pub concurrency_group: Option<ConcurrencyGroupId>,
    pub virtualize_mode: VirtualizeMode,
    pub birth_frame: u64,
    pub start_frame: u64,
    pub source: VoiceSource,
    pub source_rate: u32,
    pub source_channels: u16,
    pub total_frames: usize,
    pub cursor: f64,
    pub has_looped: bool,
    pub loop_region: Option<LoopRegion>,
    pub user_gain: f32,
    pub user_pitch: f32,
    pub spatial: Option<Source3D>,
    pub occlusion: OcclusionResult,
    pub user_lpf_hz: Option<f32>,
    pub modulation: VoiceModConfig,
    pub hdr_loudness_db: f32,
    pub reverb_send: f32,
    pub audibility: f32,
    pub doppler_ratio: f32,
    pub markers: [MarkerPoint; MAX_MARKERS_PER_CLIP],
    pub marker_count: usize,
    pub sample_rate: f64,
}

impl VirtualVoiceSlot {
    pub fn empty(sample_rate: u32) -> Self {
        Self {
            active: false,
            pending_retire: false,
            id: VoiceId(0),
            bus: BusId::Effects,
            priority: VoicePriority(0),
            concurrency_group: None,
            virtualize_mode: VirtualizeMode::Disabled,
            birth_frame: 0,
            start_frame: 0,
            source: VoiceSource::Empty,
            source_rate: sample_rate.max(1),
            source_channels: 1,
            total_frames: 0,
            cursor: 0.0,
            has_looped: false,
            loop_region: None,
            user_gain: 0.0,
            user_pitch: 1.0,
            spatial: None,
            occlusion: OcclusionResult::unobstructed(),
            user_lpf_hz: None,
            modulation: VoiceModConfig::default(),
            hdr_loudness_db: 0.0,
            reverb_send: 0.0,
            audibility: 0.0,
            doppler_ratio: 1.0,
            markers: [MarkerPoint::default(); MAX_MARKERS_PER_CLIP],
            marker_count: 0,
            sample_rate: f64::from(sample_rate.max(1)),
        }
    }

    pub fn is_free(&self) -> bool {
        !self.active && !self.pending_retire
    }

    /// Initializes this virtual slot directly from incoming [`PlayParams`] (e.g. an out-of-range
    /// looping sound that does not need a real slot yet).
    #[allow(clippy::too_many_arguments)]
    pub fn init_from_params(
        &mut self,
        params: PlayParams,
        source: VoiceSource,
        source_rate: u32,
        source_channels: u16,
        now_frame: u64,
        listener: &Listener,
        doppler: &DopplerConfig,
    ) {
        self.active = true;
        self.pending_retire = false;
        self.id = params.voice_id;
        self.bus = params.bus;
        self.priority = params.priority;
        self.concurrency_group = params.concurrency_group;
        self.virtualize_mode = params.effective_virtualize_mode();
        self.birth_frame = now_frame;
        self.start_frame = params.start_frame;
        self.total_frames = source.total_frames();
        self.source = source;
        self.source_rate = source_rate.max(1);
        self.source_channels = source_channels.clamp(1, 8);
        self.cursor = params.start_offset_frames as f64;
        self.has_looped = false;
        self.loop_region = params.loop_region;
        self.user_gain = if params.gain.is_finite() {
            params.gain.clamp(0.0, 8.0)
        } else {
            0.0
        };
        self.user_pitch = if params.pitch.is_finite() {
            params.pitch.clamp(0.0625, 16.0)
        } else {
            1.0
        };
        self.spatial = params.spatial;
        self.occlusion = params.occlusion;
        self.user_lpf_hz = params.low_pass_hz;
        self.modulation = params.modulation;
        self.hdr_loudness_db = if params.hdr_loudness_db.is_finite() {
            params.hdr_loudness_db.clamp(-96.0, 96.0)
        } else {
            0.0
        };
        self.reverb_send = if params.reverb_send.is_finite() {
            params.reverb_send.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.markers = params.markers;
        self.marker_count = params.marker_count.min(MAX_MARKERS_PER_CLIP);
        self.refresh_audibility(listener, doppler);
    }

    /// Recomputes audibility and Doppler ratio without computing pan matrices.
    pub fn refresh_audibility(&mut self, listener: &Listener, doppler: &DopplerConfig) {
        let occ = self.occlusion.gain_scale.clamp(0.0, 1.0);
        if let Some(src) = self.spatial {
            let blend = src.spatial_blend.clamp(0.0, 1.0);
            if blend <= 1e-6 {
                self.audibility = self.user_gain * occ;
                self.doppler_ratio = 1.0;
                return;
            }
            let dx = src.position[0] - listener.position[0];
            let dy = src.position[1] - listener.position[1];
            let dz = src.position[2] - listener.position[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if let DistanceModel::Linear { max_distance, .. } = src.distance_model {
                let max_d = max_distance.max(0.0);
                if dist_sq >= max_d * max_d && blend >= 1.0 - 1e-6 {
                    self.audibility = 0.0;
                    self.doppler_ratio = 1.0;
                    return;
                }
            }
            let dist = dist_sq.sqrt();
            let dist_atten = src.distance_model.attenuation(dist);
            if dist_atten <= 1e-7 && blend >= 1.0 - 1e-6 {
                self.audibility = 0.0;
                self.doppler_ratio = 1.0;
                return;
            }
            let cone_atten = if dist > 1e-5 && src.cone.outer_gain < 1.0 - 1e-6 {
                let inv = -1.0 / dist;
                let dir_to_listener = [dx * inv, dy * inv, dz * inv];
                let dlen = (src.direction[0] * src.direction[0]
                    + src.direction[1] * src.direction[1]
                    + src.direction[2] * src.direction[2])
                    .sqrt();
                let sdir = if dlen > 1e-6 {
                    [
                        src.direction[0] / dlen,
                        src.direction[1] / dlen,
                        src.direction[2] / dlen,
                    ]
                } else {
                    [0.0, 0.0, -1.0]
                };
                src.cone.evaluate(sdir, dir_to_listener).0
            } else {
                1.0
            };
            let raw_atten = dist_atten * cone_atten;
            let atten = 1.0 + (raw_atten - 1.0) * blend;
            self.audibility = self.user_gain * atten * occ;
            let has_motion = listener.velocity[0] != 0.0
                || listener.velocity[1] != 0.0
                || listener.velocity[2] != 0.0
                || src.velocity[0] != 0.0
                || src.velocity[1] != 0.0
                || src.velocity[2] != 0.0;
            if has_motion && doppler.factor > 0.0 && src.doppler_scale > 0.0 {
                let raw_dop = compute_doppler_ratio(
                    listener.position,
                    listener.velocity,
                    src.position,
                    src.velocity,
                    doppler,
                    src.doppler_scale,
                );
                self.doppler_ratio = 1.0 + (raw_dop - 1.0) * blend;
            } else {
                self.doppler_ratio = 1.0;
            }
        } else {
            self.audibility = self.user_gain * occ;
            self.doppler_ratio = 1.0;
        }
    }

    pub fn dist_sq_to(&self, listener_pos: [f32; 3]) -> f32 {
        match self.spatial {
            Some(s) => {
                let dx = s.position[0] - listener_pos[0];
                let dy = s.position[1] - listener_pos[1];
                let dz = s.position[2] - listener_pos[2];
                dx * dx + dy * dy + dz * dz
            }
            None => 0.0,
        }
    }

    /// Advances the virtual voice playhead by `frames` mixer samples in O(1) time without running
    /// any resampling, filtering, panning, or reverb DSP.
    #[inline]
    pub fn advance_block<F>(&mut self, block_start_frame: u64, frames: usize, mut on_marker: F)
    where
        F: FnMut(VoiceId, u32, u64),
    {
        if !self.active || self.virtualize_mode != VirtualizeMode::PlayWhenSilent {
            return;
        }
        let block_end = block_start_frame + frames as u64;
        if self.start_frame >= block_end {
            return;
        }
        let start_offset = self.start_frame.saturating_sub(block_start_frame) as usize;
        let active_frames = frames - start_offset;
        if active_frames == 0 {
            return;
        }

        let ratio = ((f64::from(self.source_rate) / self.sample_rate)
            * f64::from(self.user_pitch)
            * f64::from(self.doppler_ratio))
        .clamp(0.03125, 16.0);
        let delta = ratio * (active_frames as f64);

        let Some(lr) = self.loop_region else {
            self.cursor += delta;
            return;
        };
        let end = if self.total_frames > 0 {
            (lr.end_frame as usize).min(self.total_frames) as f64
        } else {
            lr.end_frame as f64
        };
        let start = lr.start_frame as f64;
        let loop_len = end - start;
        if loop_len <= 0.0 {
            self.cursor += delta;
            return;
        }

        if self.marker_count == 0 {
            let next_pos = self.cursor + delta;
            if next_pos >= end {
                self.cursor = start + (next_pos - end) % loop_len;
                self.has_looped = true;
            } else {
                self.cursor = next_pos;
            }
            return;
        }

        // Exact sample-stepped marker checking only when markers are actually attached.
        for f in start_offset..frames {
            let prev = self.cursor;
            let next_raw = prev + ratio;
            let wrapped = next_raw >= end;
            let next = if wrapped {
                self.has_looped = true;
                start + (next_raw - end) % loop_len
            } else {
                next_raw
            };
            self.cursor = next;
            let mixer_frame = block_start_frame + f as u64;
            for m in &self.markers[..self.marker_count] {
                let mf = m.frame as f64;
                let crossed = if !wrapped {
                    mf >= prev && mf < next
                } else {
                    (mf >= prev && mf < end) || (mf >= start && mf < next)
                };
                if crossed {
                    on_marker(self.id, m.id, mixer_frame);
                }
            }
        }
    }
}

/// Single pre-allocated real voice slot inside the real-time mixer.
pub(crate) struct VoiceSlot {
    pub lifecycle: VoiceLifecycle,
    pub id: VoiceId,
    pub bus: BusId,
    pub priority: VoicePriority,
    pub concurrency_group: Option<ConcurrencyGroupId>,
    pub virtualize_mode: VirtualizeMode,
    pub birth_frame: u64,
    pub start_frame: u64,
    pub scheduled_stop_frame: Option<u64>,
    pub scheduled_stop_fade: Option<u32>,
    pub source: VoiceSource,
    pub source_rate: u32,
    pub source_channels: u16,
    pub cursor: f64,
    pub has_looped: bool,
    pub loop_region: Option<LoopRegion>,
    pub user_gain: f32,
    pub user_pitch: f32,
    pub spatial: Option<Source3D>,
    pub occlusion: OcclusionResult,
    pub spatial_atten: f32,
    pub doppler_ratio: f32,
    pub cone_lpf_hz: Option<f32>,
    pub user_lpf_hz: Option<f32>,
    pub gain_smoother: Smoother,
    pub fade_smoother: Smoother,
    pub hdr_smoother: Smoother,
    pub hdr_loudness_db: f32,
    pub mod_config: VoiceModConfig,
    pub mod_state: VoiceModState,
    pub reverb_send: Smoother,
    pub pan_smoothers: [Smoother; MAX_OUTPUT_CHANNELS],
    pub lpf_mix: Smoother,
    pub lpf_hz: Smoother,
    pub lpf_enabled: bool,
    pub lpf_filters: [SmoothBiquad; 2],
    pub hrtf: Box<HrtfVoiceState>,
    pub markers: [MarkerPoint; MAX_MARKERS_PER_CLIP],
    pub marker_count: usize,
    pub last_output: [f32; MAX_OUTPUT_CHANNELS],
    pub sample_rate: f64,
    pub smooth_frames: u32,
}

impl VoiceSlot {
    pub fn new(sample_rate: u32, smooth_frames: u32) -> Self {
        let sr = f64::from(sample_rate.max(1));
        Self {
            lifecycle: VoiceLifecycle::Free,
            id: VoiceId(0),
            bus: BusId::Effects,
            priority: VoicePriority(0),
            concurrency_group: None,
            virtualize_mode: VirtualizeMode::Disabled,
            birth_frame: 0,
            start_frame: 0,
            scheduled_stop_frame: None,
            scheduled_stop_fade: None,
            source: VoiceSource::Empty,
            source_rate: sample_rate,
            source_channels: 1,
            cursor: 0.0,
            has_looped: false,
            loop_region: None,
            user_gain: 1.0,
            user_pitch: 1.0,
            spatial: None,
            occlusion: OcclusionResult::unobstructed(),
            spatial_atten: 1.0,
            doppler_ratio: 1.0,
            cone_lpf_hz: None,
            user_lpf_hz: None,
            gain_smoother: Smoother::new(1.0),
            fade_smoother: Smoother::new(1.0),
            hdr_smoother: Smoother::new(1.0),
            hdr_loudness_db: 0.0,
            mod_config: VoiceModConfig::default(),
            mod_state: VoiceModState::new(sample_rate.max(1)),
            reverb_send: Smoother::new(0.0),
            pan_smoothers: [Smoother::new(0.0); MAX_OUTPUT_CHANNELS],
            lpf_mix: Smoother::new(0.0),
            lpf_hz: Smoother::new(20_000.0),
            lpf_enabled: false,
            lpf_filters: [SmoothBiquad::passthrough(); 2],
            hrtf: Box::new(HrtfVoiceState::new(smooth_frames)),
            markers: [MarkerPoint::default(); MAX_MARKERS_PER_CLIP],
            marker_count: 0,
            last_output: [0.0; MAX_OUTPUT_CHANNELS],
            sample_rate: sr,
            smooth_frames,
        }
    }

    /// Initializes this voice slot for immediate or sample-accurate scheduled playback.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        params: PlayParams,
        source: VoiceSource,
        source_rate: u32,
        source_channels: u16,
        now_frame: u64,
        listener: &Listener,
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
        hrtf_dataset: &HrtfDataset,
    ) {
        self.lifecycle = VoiceLifecycle::Active;
        self.id = params.voice_id;
        self.bus = params.bus;
        self.priority = params.priority;
        self.concurrency_group = params.concurrency_group;
        self.virtualize_mode = params.effective_virtualize_mode();
        self.birth_frame = now_frame;
        self.start_frame = params.start_frame;
        self.scheduled_stop_frame = None;
        self.scheduled_stop_fade = None;
        self.source = source;
        self.source_rate = source_rate.max(1);
        self.source_channels = source_channels.clamp(1, 8);
        self.cursor = params.start_offset_frames as f64;
        self.has_looped = false;
        self.loop_region = params.loop_region;
        self.user_gain = if params.gain.is_finite() {
            params.gain.clamp(0.0, 8.0)
        } else {
            0.0
        };
        self.user_pitch = if params.pitch.is_finite() {
            params.pitch.clamp(0.0625, 16.0)
        } else {
            1.0
        };
        self.spatial = params.spatial;
        self.occlusion = params.occlusion;
        self.user_lpf_hz = params.low_pass_hz;
        self.hdr_loudness_db = if params.hdr_loudness_db.is_finite() {
            params.hdr_loudness_db.clamp(-96.0, 96.0)
        } else {
            0.0
        };
        self.hdr_smoother.reset(1.0);
        self.mod_config = params.modulation;
        self.mod_state.reset(params.modulation);
        self.markers = params.markers;
        self.marker_count = params.marker_count.min(MAX_MARKERS_PER_CLIP);
        self.last_output = [0.0; MAX_OUTPUT_CHANNELS];
        self.hrtf.reset(self.smooth_frames);

        self.init_spatial_and_fade(
            params.fade_in_frames,
            params.reverb_send,
            listener,
            doppler,
            layout,
            hrtf_dataset,
        );
    }

    /// Promotes a [`VirtualVoiceSlot`] into this real voice slot, preserving exact playhead
    /// cursor (or restarting if `RestartOnResume`) and fading in smoothly without clicks.
    pub fn realize_from_virtual(
        &mut self,
        virt: &mut VirtualVoiceSlot,
        now_frame: u64,
        listener: &Listener,
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
        hrtf_dataset: &HrtfDataset,
    ) {
        let source = std::mem::replace(&mut virt.source, VoiceSource::Empty);
        virt.active = false;
        virt.pending_retire = false;

        self.lifecycle = VoiceLifecycle::Active;
        self.id = virt.id;
        self.bus = virt.bus;
        self.priority = virt.priority;
        self.concurrency_group = virt.concurrency_group;
        self.virtualize_mode = virt.virtualize_mode;
        self.birth_frame = virt.birth_frame;
        self.start_frame = virt.start_frame.max(now_frame);
        self.scheduled_stop_frame = None;
        self.scheduled_stop_fade = None;
        self.source = source;
        self.source_rate = virt.source_rate;
        self.source_channels = virt.source_channels;
        if virt.virtualize_mode == VirtualizeMode::RestartOnResume {
            self.cursor = virt.loop_region.map_or(0.0, |lr| lr.start_frame as f64);
            self.has_looped = false;
        } else {
            self.cursor = virt.cursor;
            self.has_looped = virt.has_looped;
        }
        self.loop_region = virt.loop_region;
        self.user_gain = virt.user_gain;
        self.user_pitch = virt.user_pitch;
        self.spatial = virt.spatial;
        self.occlusion = virt.occlusion;
        self.user_lpf_hz = virt.user_lpf_hz;
        self.hdr_loudness_db = virt.hdr_loudness_db;
        self.hdr_smoother.reset(1.0);
        self.mod_config = virt.modulation;
        self.mod_state.reset(virt.modulation);
        self.markers = virt.markers;
        self.marker_count = virt.marker_count;
        self.last_output = [0.0; MAX_OUTPUT_CHANNELS];
        self.hrtf.reset(self.smooth_frames);

        self.init_spatial_and_fade(
            self.smooth_frames,
            virt.reverb_send,
            listener,
            doppler,
            layout,
            hrtf_dataset,
        );
    }

    /// Demotes this real voice slot into `virt`, transferring ownership of `self.source` and
    /// preserving the exact playhead cursor without allocating or dropping on the RT thread.
    pub fn demote_into_virtual(
        &mut self,
        virt: &mut VirtualVoiceSlot,
        listener: &Listener,
        doppler: &DopplerConfig,
    ) {
        let source = std::mem::replace(&mut self.source, VoiceSource::Empty);
        self.lifecycle = VoiceLifecycle::Free;

        virt.active = true;
        virt.pending_retire = false;
        virt.id = self.id;
        virt.bus = self.bus;
        virt.priority = self.priority;
        virt.concurrency_group = self.concurrency_group;
        virt.virtualize_mode = self.virtualize_mode;
        virt.birth_frame = self.birth_frame;
        virt.start_frame = self.start_frame;
        virt.total_frames = source.total_frames();
        virt.source = source;
        virt.source_rate = self.source_rate;
        virt.source_channels = self.source_channels;
        virt.cursor = self.cursor;
        virt.has_looped = self.has_looped;
        virt.loop_region = self.loop_region;
        virt.user_gain = self.user_gain;
        virt.user_pitch = self.user_pitch;
        virt.spatial = self.spatial;
        virt.occlusion = self.occlusion;
        virt.user_lpf_hz = self.user_lpf_hz;
        virt.modulation = self.mod_config;
        virt.hdr_loudness_db = self.hdr_loudness_db;
        virt.reverb_send = self.reverb_send.target();
        virt.markers = self.markers;
        virt.marker_count = self.marker_count;
        virt.refresh_audibility(listener, doppler);
    }

    fn init_spatial_and_fade(
        &mut self,
        fade_in_frames: u32,
        reverb_send: f32,
        listener: &Listener,
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
        hrtf_dataset: &HrtfDataset,
    ) {
        let mut init_pans = [0.0_f32; MAX_OUTPUT_CHANNELS];
        if let Some(src3d) = self.spatial {
            let res = evaluate_spatial(listener, &src3d, doppler, layout);
            self.spatial_atten = res.attenuation;
            self.doppler_ratio = res.doppler_ratio;
            self.cone_lpf_hz = res.cone_lpf_hz;
            init_pans = res.channel_gains;
            if listener.output_mode == ListenerOutputMode::Headphones && src3d.spatial_blend > 1e-6
            {
                self.hrtf
                    .set_target_dir(hrtf_dataset, res.listener_dir, src3d.spatial_blend, true);
            } else {
                self.hrtf.set_target(None, 0.0, true);
            }
        } else {
            self.spatial_atten = 1.0;
            self.doppler_ratio = 1.0;
            self.cone_lpf_hz = None;
            center_gains(layout, &mut init_pans);
            self.hrtf.set_target(None, 0.0, true);
        }

        let eff_gain = self.effective_target_gain();
        self.gain_smoother.reset(eff_gain);
        if fade_in_frames > 0 {
            self.fade_smoother.reset(0.0);
            self.fade_smoother.set_target(1.0, fade_in_frames);
        } else {
            self.fade_smoother.reset(1.0);
        }
        self.reverb_send.reset(if reverb_send.is_finite() {
            reverb_send.clamp(0.0, 1.0)
        } else {
            0.0
        });
        for c in 0..MAX_OUTPUT_CHANNELS {
            self.pan_smoothers[c].reset(init_pans[c]);
        }

        self.apply_voice_lpf(true);
    }

    #[inline]
    pub fn effective_target_gain(&self) -> f32 {
        self.user_gain * self.spatial_atten * self.occlusion.gain_scale.clamp(0.0, 1.0)
    }

    pub fn dist_sq_to(&self, listener_pos: [f32; 3]) -> f32 {
        match self.spatial {
            Some(s) => {
                let dx = s.position[0] - listener_pos[0];
                let dy = s.position[1] - listener_pos[1];
                let dz = s.position[2] - listener_pos[2];
                dx * dx + dy * dy + dz * dz
            }
            None => 0.0,
        }
    }

    /// Only `Active` or `Virtualizing` looping memory voices may move into a virtual slot.
    /// `Stopping` voices must ALWAYS finish/retire and must NEVER be demoted to virtual.
    pub fn is_virtualizable(&self) -> bool {
        matches!(
            self.lifecycle,
            VoiceLifecycle::Active | VoiceLifecycle::Virtualizing
        ) && self.virtualize_mode != VirtualizeMode::Disabled
            && self.loop_region.is_some()
            && matches!(self.source, VoiceSource::Memory(_))
    }

    pub fn update_spatial(
        &mut self,
        listener: &Listener,
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
        hrtf_dataset: &HrtfDataset,
    ) {
        self.update_spatial_with_basis(listener, listener.basis(), doppler, layout, hrtf_dataset);
    }

    pub fn update_spatial_with_basis(
        &mut self,
        listener: &Listener,
        basis: ([f32; 3], [f32; 3], [f32; 3]),
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
        hrtf_dataset: &HrtfDataset,
    ) {
        let Some(src3d) = self.spatial else {
            self.hrtf.set_target(None, 0.0, false);
            return;
        };
        let res = evaluate_spatial_with_basis(listener, basis, &src3d, doppler, layout);
        self.spatial_atten = res.attenuation;
        self.doppler_ratio = res.doppler_ratio;
        self.cone_lpf_hz = res.cone_lpf_hz;
        let eff = self.effective_target_gain();
        self.gain_smoother.set_target(eff, self.smooth_frames);
        for c in 0..layout.channels() {
            self.pan_smoothers[c].set_target(res.channel_gains[c], self.smooth_frames);
        }
        if listener.output_mode == ListenerOutputMode::Headphones && src3d.spatial_blend > 1e-6 {
            self.hrtf
                .set_target_dir(hrtf_dataset, res.listener_dir, src3d.spatial_blend, false);
        } else {
            self.hrtf.set_target(None, 0.0, false);
        }
        self.apply_voice_lpf(false);
    }

    pub fn set_user_gain(&mut self, gain: f32, fade_frames: Option<u32>) {
        self.user_gain = if gain.is_finite() {
            gain.clamp(0.0, 8.0)
        } else {
            0.0
        };
        let eff = self.effective_target_gain();
        self.gain_smoother
            .set_target(eff, fade_frames.unwrap_or(self.smooth_frames));
    }

    pub fn set_user_pitch(&mut self, pitch: f32) {
        if pitch.is_finite() {
            self.user_pitch = pitch.clamp(0.0625, 16.0);
        }
    }

    pub fn set_occlusion(&mut self, occlusion: OcclusionResult) {
        self.occlusion = occlusion;
        let eff = self.effective_target_gain();
        self.gain_smoother.set_target(eff, self.smooth_frames);
        self.apply_voice_lpf(false);
    }

    pub fn set_user_low_pass(&mut self, cutoff_hz: Option<f32>) {
        self.user_lpf_hz = cutoff_hz.filter(|hz| hz.is_finite());
        self.apply_voice_lpf(false);
    }

    pub fn set_modulation(&mut self, modulation: VoiceModConfig) {
        self.mod_config = modulation;
        self.mod_state.set_config(modulation);
    }

    pub fn set_hdr_gain(&mut self, gain: f32, ramp_frames: u32) {
        self.hdr_smoother
            .set_target(gain.clamp(0.0, 1.0), ramp_frames);
    }

    #[inline]
    pub fn effective_hdr_db(&self) -> f32 {
        self.hdr_loudness_db + crate::effects::linear_to_db(self.effective_target_gain())
    }

    pub fn set_reverb_send(&mut self, send: f32) {
        let s = if send.is_finite() {
            send.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.reverb_send.set_target(s, self.smooth_frames);
    }

    pub fn begin_stop(&mut self, fade_frames: Option<u32>) {
        if !matches!(
            self.lifecycle,
            VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
        ) {
            return;
        }
        self.scheduled_stop_frame = None;
        self.scheduled_stop_fade = None;
        self.mod_state.trigger_release();
        self.lifecycle = VoiceLifecycle::Stopping;
        let frames = fade_frames.unwrap_or(self.smooth_frames);
        if frames == 0 {
            self.fade_smoother.reset(0.0);
            self.mark_pending_retire();
        } else {
            self.fade_smoother.set_target(0.0, frames);
        }
    }

    /// Schedules a sample-accurate stop beginning at `stop_frame` (if `stop_frame <= now_frame`,
    /// begins stopping immediately).
    pub fn schedule_stop(&mut self, stop_frame: u64, fade_frames: Option<u32>, now_frame: u64) {
        if !matches!(
            self.lifecycle,
            VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
        ) {
            return;
        }
        if stop_frame <= now_frame {
            self.begin_stop(fade_frames);
        } else {
            self.scheduled_stop_frame = Some(stop_frame);
            self.scheduled_stop_fade = fade_frames;
        }
    }

    /// Begins a smooth click-free fade to zero before demoting into a virtual voice slot.
    pub fn begin_virtualize(&mut self) {
        if self.lifecycle != VoiceLifecycle::Active || !self.is_virtualizable() {
            return;
        }
        self.lifecycle = VoiceLifecycle::Virtualizing;
        self.fade_smoother.set_target(0.0, self.smooth_frames);
    }

    /// Cancels an in-progress virtualization fade if the voice becomes audible again before
    /// the fade completes.
    pub fn cancel_virtualize(&mut self) {
        if self.lifecycle == VoiceLifecycle::Virtualizing {
            self.lifecycle = VoiceLifecycle::Active;
            self.fade_smoother.set_target(1.0, self.smooth_frames);
        }
    }

    pub fn mark_pending_retire(&mut self) {
        if let VoiceSource::Stream(ref stream) = self.source {
            stream.signal_stop();
        }
        self.lifecycle = VoiceLifecycle::PendingRetire;
    }

    fn apply_voice_lpf(&mut self, snap: bool) {
        let mut target_hz: Option<f32> = None;
        for cand in [self.occlusion.lpf_hz, self.cone_lpf_hz, self.user_lpf_hz]
            .into_iter()
            .flatten()
        {
            if cand.is_finite() {
                target_hz = Some(match target_hz {
                    Some(cur) => cur.min(cand),
                    None => cand,
                });
            }
        }
        match target_hz {
            Some(hz) if hz.is_finite() => {
                let clamped = hz.clamp(60.0, (self.sample_rate * 0.45) as f32);
                if snap || !self.lpf_enabled {
                    self.lpf_hz.reset(clamped);
                    for f in &mut self.lpf_filters {
                        f.reset();
                        f.set_low_pass(self.sample_rate, f64::from(clamped));
                    }
                } else {
                    self.lpf_hz.set_target(clamped, self.smooth_frames);
                }
                self.lpf_enabled = true;
                if snap {
                    self.lpf_mix.reset(1.0);
                } else {
                    self.lpf_mix.set_target(1.0, self.smooth_frames);
                }
            }
            _ => {
                self.lpf_enabled = false;
                if snap {
                    self.lpf_mix.reset(0.0);
                } else {
                    self.lpf_mix.set_target(0.0, self.smooth_frames);
                }
            }
        }
    }

    /// Renders this voice into `bus_buf` (`frames * out_channels`) and `reverb_buf` (`frames * 2`),
    /// returning whether it stays active, finished, or completed its fade to virtualize.
    #[allow(clippy::too_many_arguments)]
    pub fn render_into<F>(
        &mut self,
        sinc: &SincTable,
        block_start_frame: u64,
        out_channels: usize,
        frames: usize,
        bus_buf: &mut [f32],
        reverb_buf: &mut [f32],
        mut on_marker: F,
    ) -> RenderOutcome
    where
        F: FnMut(VoiceId, u32, u64),
    {
        if !matches!(
            self.lifecycle,
            VoiceLifecycle::Active | VoiceLifecycle::Stopping | VoiceLifecycle::Virtualizing
        ) {
            return RenderOutcome::Running;
        }
        let block_end_frame = block_start_frame + frames as u64;
        if self.start_frame >= block_end_frame {
            return RenderOutcome::Running;
        }
        let start_offset = self.start_frame.saturating_sub(block_start_frame) as usize;

        if let VoiceSource::Stream(ref mut stream) = self.source {
            stream.refill_window();
        }

        let ratio = (f64::from(self.source_rate) / self.sample_rate)
            * f64::from(self.user_pitch)
            * f64::from(self.doppler_ratio);
        let ratio = ratio.clamp(0.03125, 16.0);
        let src_ch = usize::from(self.source_channels);
        let is_spatial = self.spatial.is_some();
        let lpf_active =
            self.lpf_enabled || self.lpf_mix.current() > 1e-6 || self.lpf_mix.is_ramping();
        let hrtf_active = self.hrtf.is_active();
        let mod_active = self.mod_state.is_active();
        let hdr_active =
            (self.hdr_smoother.current() - 1.0).abs() > 1e-6 || self.hdr_smoother.is_ramping();

        // Fast block-resampler path for mono in-memory voices (steady-state, smoothly ramping
        // speaker panning, and binaural headphone HRTF).
        let any_ramping = self.gain_smoother.is_ramping()
            || self.fade_smoother.is_ramping()
            || hdr_active
            || self.reverb_send.is_ramping()
            || self.pan_smoothers[..out_channels]
                .iter()
                .any(Smoother::is_ramping);
        let stop_due_this_block = self
            .scheduled_stop_frame
            .is_some_and(|sf| sf < block_end_frame);

        if !lpf_active
            && !mod_active
            && !stop_due_this_block
            && self.marker_count == 0
            && self.lifecycle == VoiceLifecycle::Active
            && src_ch == 1
            && let VoiceSource::Memory(ref data) = self.source
        {
            let mut mono_buf = [0.0_f32; 256];
            let mut cursor_frame = start_offset;
            let mut outcome = RenderOutcome::Running;
            let total_src = data.frames();
            let src_samples = data.samples();

            if hrtf_active {
                let mut hrtf_l = [0.0_f32; 256];
                let mut hrtf_r = [0.0_f32; 256];
                let use_avx2 = sinc.is_using_avx2();
                let gain_ramping = self.gain_smoother.is_ramping()
                    || self.fade_smoother.is_ramping()
                    || hdr_active;
                let rev_ramping = self.reverb_send.is_ramping();

                while cursor_frame < frames {
                    let chunk = (frames - cursor_frame).min(mono_buf.len());
                    let produced = sinc.resample_mono_block(
                        src_samples,
                        total_src,
                        &mut self.cursor,
                        &mut self.has_looped,
                        ratio,
                        self.loop_region,
                        &mut mono_buf[..chunk],
                    );
                    if produced > 0 {
                        // Scale resampled mono block by gain * fade * hdr in place.
                        if !gain_ramping {
                            let g = self.gain_smoother.current()
                                * self.fade_smoother.current()
                                * self.hdr_smoother.current();
                            for s in &mut mono_buf[..produced] {
                                *s *= g;
                            }
                        } else {
                            for s in &mut mono_buf[..produced] {
                                let g = self.gain_smoother.next_value()
                                    * self.fade_smoother.next_value()
                                    * self.hdr_smoother.next_value();
                                *s *= g;
                            }
                        }

                        self.hrtf.process_block(
                            &mono_buf[..produced],
                            &mut hrtf_l[..produced],
                            &mut hrtf_r[..produced],
                            use_avx2,
                        );

                        if out_channels == 2 && self.hrtf.is_pure_binaural() {
                            self.pan_smoothers[0].skip(produced as u32);
                            self.pan_smoothers[1].skip(produced as u32);
                            let dst_slice =
                                &mut bus_buf[cursor_frame * 2..(cursor_frame + produced) * 2];
                            for ((dst, &hl), &hr) in dst_slice
                                .as_chunks_mut::<2>()
                                .0
                                .iter_mut()
                                .zip(&hrtf_l[..produced])
                                .zip(&hrtf_r[..produced])
                            {
                                dst[0] += hl;
                                dst[1] += hr;
                            }
                            if !rev_ramping {
                                let rev_send = self.reverb_send.current();
                                if rev_send > 1e-6 {
                                    let rev_slice = &mut reverb_buf
                                        [cursor_frame * 2..(cursor_frame + produced) * 2];
                                    for ((dst, &hl), &hr) in rev_slice
                                        .as_chunks_mut::<2>()
                                        .0
                                        .iter_mut()
                                        .zip(&hrtf_l[..produced])
                                        .zip(&hrtf_r[..produced])
                                    {
                                        dst[0] += hl * rev_send;
                                        dst[1] += hr * rev_send;
                                    }
                                }
                            } else {
                                let rev_slice = &mut reverb_buf
                                    [cursor_frame * 2..(cursor_frame + produced) * 2];
                                for ((dst, &hl), &hr) in rev_slice
                                    .as_chunks_mut::<2>()
                                    .0
                                    .iter_mut()
                                    .zip(&hrtf_l[..produced])
                                    .zip(&hrtf_r[..produced])
                                {
                                    let rev_send = self.reverb_send.next_value();
                                    if rev_send > 1e-6 {
                                        dst[0] += hl * rev_send;
                                        dst[1] += hr * rev_send;
                                    }
                                }
                            }
                            self.last_output[0] = hrtf_l[produced - 1];
                            self.last_output[1] = hrtf_r[produced - 1];
                        } else {
                            for i in 0..produced {
                                let f_idx = cursor_frame + i;
                                let scaled = mono_buf[i];
                                let hl = hrtf_l[i];
                                let hr = hrtf_r[i];
                                let bmix = self.hrtf.next_binaural_mix();
                                let spk_w = 1.0 - bmix;
                                let rev_send = self.reverb_send.next_value();
                                let mut out_frame = [0.0_f32; MAX_OUTPUT_CHANNELS];
                                if out_channels == 2 {
                                    let pl = self.pan_smoothers[0].next_value();
                                    let pr = self.pan_smoothers[1].next_value();
                                    let l = scaled * pl * spk_w + hl * bmix;
                                    let r = scaled * pr * spk_w + hr * bmix;
                                    bus_buf[f_idx * 2] += l;
                                    bus_buf[f_idx * 2 + 1] += r;
                                    out_frame[0] = l;
                                    out_frame[1] = r;
                                    if rev_send > 1e-6 {
                                        reverb_buf[f_idx * 2] += l * rev_send;
                                        reverb_buf[f_idx * 2 + 1] += r * rev_send;
                                    }
                                } else {
                                    let base = f_idx * out_channels;
                                    for c in 0..out_channels {
                                        let p = self.pan_smoothers[c].next_value();
                                        let h_ch = match c {
                                            0 => hl,
                                            1 => hr,
                                            _ => 0.0,
                                        };
                                        let v = scaled * p * spk_w + h_ch * bmix;
                                        bus_buf[base + c] += v;
                                        out_frame[c] = v;
                                    }
                                    if rev_send > 1e-6 {
                                        let (rl, rr) =
                                            crate::effects::stereo_tap(&out_frame[..out_channels]);
                                        reverb_buf[f_idx * 2] += rl * rev_send;
                                        reverb_buf[f_idx * 2 + 1] += rr * rev_send;
                                    }
                                }
                                self.last_output = out_frame;
                            }
                        }
                    }
                    cursor_frame += produced;
                    if produced < chunk {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                }
            } else if !any_ramping {
                let gain = self.gain_smoother.current() * self.fade_smoother.current();
                let rev_send = self.reverb_send.current();
                let mut ch_gains = [0.0_f32; MAX_OUTPUT_CHANNELS];
                for c in 0..out_channels {
                    ch_gains[c] = gain * self.pan_smoothers[c].current();
                }
                let mut last_sample = 0.0_f32;

                while cursor_frame < frames {
                    let chunk = (frames - cursor_frame).min(mono_buf.len());
                    let produced = sinc.resample_mono_block(
                        src_samples,
                        total_src,
                        &mut self.cursor,
                        &mut self.has_looped,
                        ratio,
                        self.loop_region,
                        &mut mono_buf[..chunk],
                    );
                    if produced > 0 {
                        last_sample = mono_buf[produced - 1];
                        if out_channels == 2 {
                            let gl = ch_gains[0];
                            let gr = ch_gains[1];
                            let dst_slice =
                                &mut bus_buf[cursor_frame * 2..(cursor_frame + produced) * 2];
                            for (dst, &s) in dst_slice
                                .as_chunks_mut::<2>()
                                .0
                                .iter_mut()
                                .zip(&mono_buf[..produced])
                            {
                                dst[0] += s * gl;
                                dst[1] += s * gr;
                            }
                            if rev_send > 1e-6 {
                                let rl = gl * rev_send;
                                let rr = gr * rev_send;
                                let rev_slice = &mut reverb_buf
                                    [cursor_frame * 2..(cursor_frame + produced) * 2];
                                for (dst, &s) in rev_slice
                                    .as_chunks_mut::<2>()
                                    .0
                                    .iter_mut()
                                    .zip(&mono_buf[..produced])
                                {
                                    dst[0] += s * rl;
                                    dst[1] += s * rr;
                                }
                            }
                        } else {
                            for (i, &s) in mono_buf[..produced].iter().enumerate() {
                                let f_idx = cursor_frame + i;
                                let base = f_idx * out_channels;
                                let mut out_frame = [0.0_f32; MAX_OUTPUT_CHANNELS];
                                for c in 0..out_channels {
                                    let v = s * ch_gains[c];
                                    bus_buf[base + c] += v;
                                    out_frame[c] = v;
                                }
                                if rev_send > 1e-6 {
                                    let (rl, rr) =
                                        crate::effects::stereo_tap(&out_frame[..out_channels]);
                                    reverb_buf[f_idx * 2] += rl * rev_send;
                                    reverb_buf[f_idx * 2 + 1] += rr * rev_send;
                                }
                            }
                        }
                    }
                    cursor_frame += produced;
                    if produced < chunk {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                }
                for c in 0..out_channels {
                    self.last_output[c] = last_sample * ch_gains[c];
                }
            } else if out_channels == 2
                && !self.fade_smoother.is_ramping()
                && !hdr_active
                && !self.reverb_send.is_ramping()
            {
                // Fast segmented linear-ramp stereo path for moving 3D voices: bit-identical to
                // per-sample `Smoother::next_value()` with zero branches in the inner loop.
                let fixed_gain = self.fade_smoother.current() * self.hdr_smoother.current();
                let rev_send = self.reverb_send.current();
                let has_rev = rev_send > 1e-6;
                let mut last_l = self.last_output[0];
                let mut last_r = self.last_output[1];

                while cursor_frame < frames {
                    let chunk = (frames - cursor_frame).min(mono_buf.len());
                    let produced = sinc.resample_mono_block(
                        src_samples,
                        total_src,
                        &mut self.cursor,
                        &mut self.has_looped,
                        ratio,
                        self.loop_region,
                        &mut mono_buf[..chunk],
                    );
                    let mut i = 0usize;
                    while i < produced {
                        let left = produced - i;
                        let rg = self.gain_smoother.remaining();
                        let r0 = self.pan_smoothers[0].remaining();
                        let r1 = self.pan_smoothers[1].remaining();
                        let seg_before_snap = |rem: u32| -> usize {
                            if rem == 0 { left } else { (rem - 1) as usize }
                        };
                        let seg = left
                            .min(seg_before_snap(rg))
                            .min(seg_before_snap(r0))
                            .min(seg_before_snap(r1));
                        if seg > 0 {
                            let mut g = self.gain_smoother.current();
                            let dg = self.gain_smoother.step();
                            let mut pl = self.pan_smoothers[0].current();
                            let dpl = self.pan_smoothers[0].step();
                            let mut pr = self.pan_smoothers[1].current();
                            let dpr = self.pan_smoothers[1].step();
                            let f_start = cursor_frame + i;
                            let dst_slice = &mut bus_buf[f_start * 2..(f_start + seg) * 2];
                            let src_slice = &mono_buf[i..i + seg];
                            if has_rev {
                                let rev_slice = &mut reverb_buf[f_start * 2..(f_start + seg) * 2];
                                for ((dst, rev), &s) in dst_slice
                                    .as_chunks_mut::<2>()
                                    .0
                                    .iter_mut()
                                    .zip(rev_slice.as_chunks_mut::<2>().0.iter_mut())
                                    .zip(src_slice)
                                {
                                    g += dg;
                                    pl += dpl;
                                    pr += dpr;
                                    let scaled = s * (g * fixed_gain);
                                    let l = scaled * pl;
                                    let r = scaled * pr;
                                    dst[0] += l;
                                    dst[1] += r;
                                    rev[0] += l * rev_send;
                                    rev[1] += r * rev_send;
                                    last_l = l;
                                    last_r = r;
                                }
                            } else {
                                for (dst, &s) in
                                    dst_slice.as_chunks_mut::<2>().0.iter_mut().zip(src_slice)
                                {
                                    g += dg;
                                    pl += dpl;
                                    pr += dpr;
                                    let scaled = s * (g * fixed_gain);
                                    let l = scaled * pl;
                                    let r = scaled * pr;
                                    dst[0] += l;
                                    dst[1] += r;
                                    last_l = l;
                                    last_r = r;
                                }
                            }
                            let steps = seg as u32;
                            self.gain_smoother.commit_linear(g, steps);
                            self.pan_smoothers[0].commit_linear(pl, steps);
                            self.pan_smoothers[1].commit_linear(pr, steps);
                            i += seg;
                        } else {
                            let f_idx = cursor_frame + i;
                            let g = self.gain_smoother.next_value() * fixed_gain;
                            let scaled = mono_buf[i] * g;
                            let l = scaled * self.pan_smoothers[0].next_value();
                            let r = scaled * self.pan_smoothers[1].next_value();
                            bus_buf[f_idx * 2] += l;
                            bus_buf[f_idx * 2 + 1] += r;
                            if has_rev {
                                reverb_buf[f_idx * 2] += l * rev_send;
                                reverb_buf[f_idx * 2 + 1] += r * rev_send;
                            }
                            last_l = l;
                            last_r = r;
                            i += 1;
                        }
                    }
                    cursor_frame += produced;
                    if produced < chunk {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                }
                self.last_output[0] = last_l;
                self.last_output[1] = last_r;
            } else {
                // Ramping gain/fade/pan path still uses the SIMD polyphase block resampler!
                while cursor_frame < frames {
                    let chunk = (frames - cursor_frame).min(mono_buf.len());
                    let produced = sinc.resample_mono_block(
                        src_samples,
                        total_src,
                        &mut self.cursor,
                        &mut self.has_looped,
                        ratio,
                        self.loop_region,
                        &mut mono_buf[..chunk],
                    );
                    for (i, &s) in mono_buf[..produced].iter().enumerate() {
                        let f_idx = cursor_frame + i;
                        let g = self.gain_smoother.next_value()
                            * self.fade_smoother.next_value()
                            * self.hdr_smoother.next_value();
                        let rev_send = self.reverb_send.next_value();
                        let scaled = s * g;
                        let mut out_frame = [0.0_f32; MAX_OUTPUT_CHANNELS];
                        if out_channels == 2 {
                            let l = scaled * self.pan_smoothers[0].next_value();
                            let r = scaled * self.pan_smoothers[1].next_value();
                            bus_buf[f_idx * 2] += l;
                            bus_buf[f_idx * 2 + 1] += r;
                            out_frame[0] = l;
                            out_frame[1] = r;
                            if rev_send > 1e-6 {
                                reverb_buf[f_idx * 2] += l * rev_send;
                                reverb_buf[f_idx * 2 + 1] += r * rev_send;
                            }
                        } else {
                            let base = f_idx * out_channels;
                            for c in 0..out_channels {
                                let v = scaled * self.pan_smoothers[c].next_value();
                                bus_buf[base + c] += v;
                                out_frame[c] = v;
                            }
                            if rev_send > 1e-6 {
                                let (rl, rr) =
                                    crate::effects::stereo_tap(&out_frame[..out_channels]);
                                reverb_buf[f_idx * 2] += rl * rev_send;
                                reverb_buf[f_idx * 2 + 1] += rr * rev_send;
                            }
                        }
                        self.last_output = out_frame;
                    }
                    cursor_frame += produced;
                    if produced < chunk {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                }
            }

            if outcome == RenderOutcome::Finished {
                self.mark_pending_retire();
            }
            return outcome;
        }

        let mut outcome = RenderOutcome::Running;
        for frame in start_offset..frames {
            let cur_mixer_frame = block_start_frame + frame as u64;
            if let Some(sf) = self.scheduled_stop_frame
                && cur_mixer_frame >= sf
            {
                let fade = self.scheduled_stop_fade;
                self.begin_stop(fade);
                if self.lifecycle == VoiceLifecycle::PendingRetire {
                    outcome = RenderOutcome::Finished;
                    break;
                }
            }
            let mod_sample = if mod_active {
                Some(self.mod_state.next_sample())
            } else {
                None
            };
            let mod_gain = mod_sample.map_or(1.0, |m| m.gain_mult);
            let sample_ratio = if let Some(m) = mod_sample
                && m.pitch_st.abs() > 1e-5
            {
                (ratio * 2.0_f64.powf(f64::from(m.pitch_st) / 12.0)).clamp(0.03125, 16.0)
            } else {
                ratio
            };

            let gain = self.gain_smoother.next_value()
                * self.fade_smoother.next_value()
                * self.hdr_smoother.next_value()
                * mod_gain;
            let rev_send = self.reverb_send.next_value();
            let mod_drives_lpf = mod_sample.is_some_and(|m| m.drives_lpf);
            let effective_lpf_active = lpf_active || mod_drives_lpf;
            let lpf_mix = if mod_drives_lpf {
                let _ = self.lpf_mix.next_value();
                1.0
            } else {
                self.lpf_mix.next_value()
            };
            if effective_lpf_active {
                let was_ramping = self.lpf_hz.is_ramping();
                let base_hz = if was_ramping {
                    self.lpf_hz.next_value()
                } else if self.lpf_enabled {
                    self.lpf_hz.current()
                } else {
                    2_000.0
                };
                if mod_drives_lpf {
                    let mod_hz = (base_hz + mod_sample.unwrap().lpf_hz_offset)
                        .clamp(60.0, (self.sample_rate * 0.45) as f32);
                    if (frame & 15) == 0 || frame == start_offset {
                        for f in &mut self.lpf_filters {
                            f.set_low_pass(self.sample_rate, f64::from(mod_hz));
                        }
                    }
                } else if was_ramping && ((frame & 15) == 0 || !self.lpf_hz.is_ramping()) {
                    for f in &mut self.lpf_filters {
                        f.set_low_pass(self.sample_rate, f64::from(base_hz));
                    }
                }
            }

            let mut pans = [0.0_f32; MAX_OUTPUT_CHANNELS];
            for c in 0..out_channels {
                pans[c] = self.pan_smoothers[c].next_value();
            }

            let mut raw = [0.0_f32; 8];
            let prev_logical_cursor;
            let next_logical_cursor;
            let wrapped_this_step;

            match &mut self.source {
                VoiceSource::Memory(data) => {
                    let total_frames = data.frames();
                    if self.loop_region.is_none() && self.cursor >= total_frames as f64 {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                    prev_logical_cursor = self.cursor;
                    sinc.sample_frame(
                        data.samples(),
                        src_ch,
                        total_frames,
                        self.cursor,
                        sample_ratio,
                        self.loop_region,
                        self.has_looped,
                        &mut raw,
                    );
                    let next_pos = self.cursor + sample_ratio;
                    if let Some(lr) = self.loop_region {
                        let end = (lr.end_frame as usize).min(total_frames) as f64;
                        let start = lr.start_frame as f64;
                        let loop_len = end - start;
                        if loop_len > 0.0 && next_pos >= end {
                            self.cursor = start + (next_pos - end) % loop_len;
                            self.has_looped = true;
                            wrapped_this_step = true;
                        } else {
                            self.cursor = next_pos;
                            wrapped_this_step = false;
                        }
                    } else {
                        self.cursor = next_pos;
                        wrapped_this_step = false;
                    }
                    next_logical_cursor = self.cursor;
                }
                VoiceSource::Stream(stream) => {
                    if stream.is_exhausted() {
                        outcome = RenderOutcome::Finished;
                        break;
                    }
                    if (stream.read_pos() as usize) + 40 >= stream.valid_frames() {
                        stream.refill_window();
                        if stream.is_exhausted() {
                            outcome = RenderOutcome::Finished;
                            break;
                        }
                    }
                    prev_logical_cursor = stream.stream_frame_cursor();
                    if stream.valid_frames() > 0 {
                        sinc.sample_window_frame(
                            stream.staging_samples(),
                            src_ch,
                            stream.valid_frames(),
                            stream.read_pos(),
                            sample_ratio,
                            &mut raw,
                        );
                        stream.advance(sample_ratio);
                    }
                    next_logical_cursor = stream.stream_frame_cursor();
                    wrapped_this_step = next_logical_cursor < prev_logical_cursor;
                }
                VoiceSource::Empty => {
                    outcome = RenderOutcome::Finished;
                    break;
                }
            }

            if self.marker_count > 0 {
                let mixer_frame = block_start_frame + frame as u64;
                for m in &self.markers[..self.marker_count] {
                    let mf = m.frame as f64;
                    let crossed = if !wrapped_this_step {
                        mf >= prev_logical_cursor && mf < next_logical_cursor
                    } else if let Some(lr) = self.loop_region {
                        (mf >= prev_logical_cursor && mf < lr.end_frame as f64)
                            || (mf >= lr.start_frame as f64 && mf < next_logical_cursor)
                    } else {
                        false
                    };
                    if crossed {
                        on_marker(self.id, m.id, mixer_frame);
                    }
                }
            }

            let base = frame * out_channels;
            let mut out_frame = [0.0_f32; MAX_OUTPUT_CHANNELS];

            if is_spatial || src_ch == 1 {
                let mut mono = 0.0_f32;
                for &s in raw.iter().take(src_ch) {
                    mono += s;
                }
                mono /= src_ch as f32;
                if effective_lpf_active {
                    let wet = self.lpf_filters[0].process(mono);
                    mono += (wet - mono) * lpf_mix;
                }
                let scaled = mono * gain;
                if hrtf_active && is_spatial {
                    let (hl, hr, bmix) = self.hrtf.process_sample(scaled);
                    let spk_w = 1.0 - bmix;
                    for c in 0..out_channels {
                        let h_ch = match c {
                            0 => hl,
                            1 => hr,
                            _ => 0.0,
                        };
                        let sample = scaled * pans[c] * spk_w + h_ch * bmix;
                        bus_buf[base + c] += sample;
                        out_frame[c] = sample;
                    }
                } else {
                    for c in 0..out_channels {
                        let sample = scaled * pans[c];
                        bus_buf[base + c] += sample;
                        out_frame[c] = sample;
                    }
                }
                if rev_send > 1e-6 {
                    let (rl, rr) = crate::effects::stereo_tap(&out_frame[..out_channels]);
                    reverb_buf[frame * 2] += rl * rev_send;
                    reverb_buf[frame * 2 + 1] += rr * rev_send;
                }
            } else if src_ch == 2 {
                let mut l = raw[0];
                let mut r = raw[1];
                if effective_lpf_active {
                    let wl = self.lpf_filters[0].process(l);
                    let wr = self.lpf_filters[1].process(r);
                    l += (wl - l) * lpf_mix;
                    r += (wr - r) * lpf_mix;
                }
                let sl = l * gain;
                let sr_s = r * gain;
                bus_buf[base] += sl;
                bus_buf[base + 1] += sr_s;
                out_frame[0] = sl;
                out_frame[1] = sr_s;
                if rev_send > 1e-6 {
                    reverb_buf[frame * 2] += sl * rev_send;
                    reverb_buf[frame * 2 + 1] += sr_s * rev_send;
                }
            } else {
                let copy_ch = src_ch.min(out_channels);
                for c in 0..copy_ch {
                    let sample = raw[c] * gain;
                    bus_buf[base + c] += sample;
                    out_frame[c] = sample;
                }
                if rev_send > 1e-6 {
                    let (rl, rr) = crate::effects::stereo_tap(&out_frame[..out_channels]);
                    reverb_buf[frame * 2] += rl * rev_send;
                    reverb_buf[frame * 2 + 1] += rr * rev_send;
                }
            }

            self.last_output = out_frame;

            if !self.fade_smoother.is_ramping() {
                if self.lifecycle == VoiceLifecycle::Stopping {
                    outcome = RenderOutcome::Finished;
                    break;
                }
                if self.lifecycle == VoiceLifecycle::Virtualizing {
                    outcome = RenderOutcome::ReadyToVirtualize;
                    break;
                }
            }
        }

        if outcome == RenderOutcome::Finished {
            self.mark_pending_retire();
        }
        outcome
    }
}
