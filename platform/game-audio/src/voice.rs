//! Mixer voice state, priorities, voice stealing policies, marker crossing detection,
//! and click-free declick tails for stolen voices.

use std::sync::Arc;

use crate::decode::{MAX_MARKERS_PER_CLIP, SoundData};
use crate::effects::{BusId, SmoothBiquad, Smoother};
use crate::resampler::{LoopRegion, SincTable};
use crate::spatial::{
    DopplerConfig, Listener, MAX_OUTPUT_CHANNELS, OcclusionResult, Source3D, SpeakerLayout,
    center_gains, evaluate_spatial,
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

/// Strategy used when all voice slots are busy and a new voice arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StealPolicy {
    /// Steal the lowest-priority voice (`<= new priority`), tie-breaking by lowest audibility.
    #[default]
    LowestPriorityThenQuietest,
    /// Steal the lowest-priority voice (`<= new priority`), tie-breaking by oldest playback age.
    LowestPriorityThenOldest,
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
    /// Optional seamless loop region `[start_frame, end_frame)`.
    pub loop_region: Option<LoopRegion>,
    /// Optional 3D spatial source configuration (`None` = 2D non-spatial).
    pub spatial: Option<Source3D>,
    /// Initial acoustic occlusion state.
    pub occlusion: OcclusionResult,
    /// Per-voice wet reverb send (`0.0..=1.0`, added on top of bus reverb send).
    pub reverb_send: f32,
    /// Fade-in duration in mixer frames (`0` = immediate start from sample 0).
    pub fade_in_frames: u32,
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
            loop_region: None,
            spatial: None,
            occlusion: OcclusionResult::unobstructed(),
            reverb_send: 0.0,
            fade_in_frames: 0,
            markers: [MarkerPoint::default(); MAX_MARKERS_PER_CLIP],
            marker_count: 0,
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

/// Active audio sample source held by a [`VoiceSlot`].
pub(crate) enum VoiceSource {
    Empty,
    Memory(Arc<SoundData>),
    Stream(Box<StreamVoiceSource>),
}

/// Lifecycle state of a voice slot inside the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceLifecycle {
    Free,
    Active,
    Stopping,
    /// Finished playing, waiting to transfer its owned resource into the lock-free retire queue
    /// (guarantees `dealloc` never runs on the audio thread even if the retire queue is momentarily full).
    PendingRetire,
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

/// Single pre-allocated voice slot inside the real-time mixer.
pub(crate) struct VoiceSlot {
    pub lifecycle: VoiceLifecycle,
    pub id: VoiceId,
    pub bus: BusId,
    pub priority: VoicePriority,
    pub birth_frame: u64,
    pub start_frame: u64,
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
    pub gain_smoother: Smoother,
    pub fade_smoother: Smoother,
    pub reverb_send: Smoother,
    pub pan_smoothers: [Smoother; MAX_OUTPUT_CHANNELS],
    pub lpf_mix: Smoother,
    pub lpf_hz: Smoother,
    pub lpf_enabled: bool,
    pub lpf_filters: [SmoothBiquad; 2],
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
            birth_frame: 0,
            start_frame: 0,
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
            gain_smoother: Smoother::new(1.0),
            fade_smoother: Smoother::new(1.0),
            reverb_send: Smoother::new(0.0),
            pan_smoothers: [Smoother::new(0.0); MAX_OUTPUT_CHANNELS],
            lpf_mix: Smoother::new(0.0),
            lpf_hz: Smoother::new(20_000.0),
            lpf_enabled: false,
            lpf_filters: [SmoothBiquad::passthrough(); 2],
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
    ) {
        self.lifecycle = VoiceLifecycle::Active;
        self.id = params.voice_id;
        self.bus = params.bus;
        self.priority = params.priority;
        self.birth_frame = now_frame;
        self.start_frame = params.start_frame;
        self.source = source;
        self.source_rate = source_rate.max(1);
        self.source_channels = source_channels.clamp(1, 8);
        self.cursor = 0.0;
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
        self.markers = params.markers;
        self.marker_count = params.marker_count.min(MAX_MARKERS_PER_CLIP);
        self.last_output = [0.0; MAX_OUTPUT_CHANNELS];

        // Evaluate initial spatial state and snap smoothers so playback begins at exact target.
        let mut init_pans = [0.0_f32; MAX_OUTPUT_CHANNELS];
        if let Some(src3d) = self.spatial {
            let res = evaluate_spatial(listener, &src3d, doppler, layout);
            self.spatial_atten = res.attenuation;
            self.doppler_ratio = res.doppler_ratio;
            self.cone_lpf_hz = res.cone_lpf_hz;
            init_pans = res.channel_gains;
        } else {
            self.spatial_atten = 1.0;
            self.doppler_ratio = 1.0;
            self.cone_lpf_hz = None;
            center_gains(layout, &mut init_pans);
        }

        let eff_gain = self.effective_target_gain();
        self.gain_smoother.reset(eff_gain);
        if params.fade_in_frames > 0 {
            self.fade_smoother.reset(0.0);
            self.fade_smoother.set_target(1.0, params.fade_in_frames);
        } else {
            self.fade_smoother.reset(1.0);
        }
        self.reverb_send.reset(if params.reverb_send.is_finite() {
            params.reverb_send.clamp(0.0, 1.0)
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

    #[inline]
    pub fn current_audibility(&self) -> f32 {
        (self.gain_smoother.current() * self.fade_smoother.current()).abs()
    }

    pub fn update_spatial(
        &mut self,
        listener: &Listener,
        doppler: &DopplerConfig,
        layout: SpeakerLayout,
    ) {
        let Some(src3d) = self.spatial else {
            return;
        };
        let res = evaluate_spatial(listener, &src3d, doppler, layout);
        self.spatial_atten = res.attenuation;
        self.doppler_ratio = res.doppler_ratio;
        self.cone_lpf_hz = res.cone_lpf_hz;
        let eff = self.effective_target_gain();
        self.gain_smoother.set_target(eff, self.smooth_frames);
        for c in 0..layout.channels() {
            self.pan_smoothers[c].set_target(res.channel_gains[c], self.smooth_frames);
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

    pub fn set_reverb_send(&mut self, send: f32) {
        let s = if send.is_finite() {
            send.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.reverb_send.set_target(s, self.smooth_frames);
    }

    pub fn begin_stop(&mut self, fade_frames: Option<u32>) {
        if self.lifecycle != VoiceLifecycle::Active && self.lifecycle != VoiceLifecycle::Stopping {
            return;
        }
        self.lifecycle = VoiceLifecycle::Stopping;
        let frames = fade_frames.unwrap_or(self.smooth_frames);
        if frames == 0 {
            self.fade_smoother.reset(0.0);
            self.mark_pending_retire();
        } else {
            self.fade_smoother.set_target(0.0, frames);
        }
    }

    pub fn mark_pending_retire(&mut self) {
        if let VoiceSource::Stream(ref stream) = self.source {
            stream.signal_stop();
        }
        self.lifecycle = VoiceLifecycle::PendingRetire;
    }

    fn apply_voice_lpf(&mut self, snap: bool) {
        let target_hz = match (self.occlusion.lpf_hz, self.cone_lpf_hz) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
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
    /// returning `true` if the voice finished naturally or completed its stop fade during this block.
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
    ) -> bool
    where
        F: FnMut(VoiceId, u32, u64),
    {
        if self.lifecycle != VoiceLifecycle::Active && self.lifecycle != VoiceLifecycle::Stopping {
            return false;
        }
        let block_end_frame = block_start_frame + frames as u64;
        if self.start_frame >= block_end_frame {
            return false;
        }
        let start_offset = self.start_frame.saturating_sub(block_start_frame) as usize;

        // Refill streaming sliding window once per block before rendering.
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

        // Fast block path for steady-state mono in-memory voices (handles 3D & 2D mono voices
        // without per-sample smoother, LPF, or marker branching).
        let any_ramping = self.gain_smoother.is_ramping()
            || self.fade_smoother.is_ramping()
            || self.reverb_send.is_ramping()
            || self.pan_smoothers[..out_channels]
                .iter()
                .any(Smoother::is_ramping);
        if !any_ramping
            && !lpf_active
            && self.marker_count == 0
            && self.lifecycle == VoiceLifecycle::Active
            && src_ch == 1
            && let VoiceSource::Memory(ref data) = self.source
        {
            let gain = self.gain_smoother.current() * self.fade_smoother.current();
            let rev_send = self.reverb_send.current();
            let mut ch_gains = [0.0_f32; MAX_OUTPUT_CHANNELS];
            for c in 0..out_channels {
                ch_gains[c] = gain * self.pan_smoothers[c].current();
            }

            let mut mono_buf = [0.0_f32; 256];
            let mut cursor_frame = start_offset;
            let mut finished = false;
            let mut last_sample = 0.0_f32;
            let total_src = data.frames();
            let src_samples = data.samples();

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
                        for (i, &s) in mono_buf[..produced].iter().enumerate() {
                            dst_slice[i * 2] += s * gl;
                            dst_slice[i * 2 + 1] += s * gr;
                        }
                        if rev_send > 1e-6 {
                            let rl = gl * rev_send;
                            let rr = gr * rev_send;
                            let rev_slice =
                                &mut reverb_buf[cursor_frame * 2..(cursor_frame + produced) * 2];
                            for (i, &s) in mono_buf[..produced].iter().enumerate() {
                                rev_slice[i * 2] += s * rl;
                                rev_slice[i * 2 + 1] += s * rr;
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
                    finished = true;
                    break;
                }
            }

            for c in 0..out_channels {
                self.last_output[c] = last_sample * ch_gains[c];
            }
            if finished {
                self.mark_pending_retire();
            }
            return finished;
        }

        let mut finished = false;
        for frame in start_offset..frames {
            let gain = self.gain_smoother.next_value() * self.fade_smoother.next_value();
            let rev_send = self.reverb_send.next_value();
            let lpf_mix = self.lpf_mix.next_value();
            if lpf_active && self.lpf_hz.is_ramping() {
                let hz = self.lpf_hz.next_value();
                if (frame & 15) == 0 || !self.lpf_hz.is_ramping() {
                    for f in &mut self.lpf_filters {
                        f.set_low_pass(self.sample_rate, f64::from(hz));
                    }
                }
            }

            let mut pans = [0.0_f32; MAX_OUTPUT_CHANNELS];
            for c in 0..out_channels {
                pans[c] = self.pan_smoothers[c].next_value();
            }

            // Sample one frame from memory or stream source.
            let mut raw = [0.0_f32; 8];
            let prev_logical_cursor;
            let next_logical_cursor;
            let wrapped_this_step;

            match &mut self.source {
                VoiceSource::Memory(data) => {
                    let total_frames = data.frames();
                    if self.loop_region.is_none() && self.cursor >= total_frames as f64 {
                        finished = true;
                        break;
                    }
                    prev_logical_cursor = self.cursor;
                    sinc.sample_frame(
                        data.samples(),
                        src_ch,
                        total_frames,
                        self.cursor,
                        ratio,
                        self.loop_region,
                        self.has_looped,
                        &mut raw,
                    );
                    let next_pos = self.cursor + ratio;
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
                        finished = true;
                        break;
                    }
                    if (stream.read_pos() as usize) + 40 >= stream.valid_frames() {
                        stream.refill_window();
                        if stream.is_exhausted() {
                            finished = true;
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
                            ratio,
                            &mut raw,
                        );
                        stream.advance(ratio);
                    }
                    next_logical_cursor = stream.stream_frame_cursor();
                    wrapped_this_step = next_logical_cursor < prev_logical_cursor;
                }
                VoiceSource::Empty => {
                    finished = true;
                    break;
                }
            }

            // Emit any timeline markers crossed by this sample step.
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

            // Apply optional per-voice occlusion/cone low-pass filter on mono or stereo downmix.
            let base = frame * out_channels;
            let mut out_frame = [0.0_f32; MAX_OUTPUT_CHANNELS];

            if is_spatial || src_ch == 1 {
                // Fold multichannel source to mono for 3D point-source spatialization.
                let mut mono = 0.0_f32;
                for &s in raw.iter().take(src_ch) {
                    mono += s;
                }
                mono /= src_ch as f32;
                if lpf_active {
                    let wet = self.lpf_filters[0].process(mono);
                    mono += (wet - mono) * lpf_mix;
                }
                let scaled = mono * gain;
                for c in 0..out_channels {
                    let sample = scaled * pans[c];
                    bus_buf[base + c] += sample;
                    out_frame[c] = sample;
                }
                if rev_send > 1e-6 {
                    let (rl, rr) = crate::effects::stereo_tap(&out_frame[..out_channels]);
                    reverb_buf[frame * 2] += rl * rev_send;
                    reverb_buf[frame * 2 + 1] += rr * rev_send;
                }
            } else if src_ch == 2 {
                // 2D stereo direct routing (preserves stereo image cleanly at unity gain!).
                let mut l = raw[0];
                let mut r = raw[1];
                if lpf_active {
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
                // Multichannel 2D direct channel-for-channel copy.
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

            if self.lifecycle == VoiceLifecycle::Stopping && !self.fade_smoother.is_ramping() {
                finished = true;
                break;
            }
        }

        if finished {
            self.mark_pending_retire();
        }
        finished
    }
}
