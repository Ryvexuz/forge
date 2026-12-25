//! Interactive music: synchronized layered stems (`InteractiveMusic`) and sample-exact musical
//! scheduling (`MusicSystem`) with tempo/time-signature grids, beat/bar/grid/marker transitions,
//! cut/crossfade/stinger/bridge/matching-position rules, parameter-driven vertical layers, and
//! playlists.
//!
//! All musical beat, bar, grid, and marker timestamps are computed directly from an exact integer
//! tick index relative to the segment origin frame (`origin + round(tick * 60 * sr / (bpm * div))`)
//! rather than incremental accumulation, guaranteeing **zero cumulative drift** over long sessions
//! at any sample rate (44.1 kHz, 48 kHz, etc.) and any block size.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::cue::DeterministicRng;
use crate::decode::SoundData;
use crate::effects::BusId;
use crate::engine::AudioEngine;
use crate::error::AudioError;
use crate::events::ParamCurve;
use crate::resampler::LoopRegion;
use crate::voice::{MarkerPoint, PlayParams, VoiceId, VoicePriority};

/// One synchronized musical stem inside an [`InteractiveMusic`] group.
#[derive(Debug, Clone)]
pub struct MusicLayer {
    pub name: String,
    pub clip: Arc<SoundData>,
    pub initial_gain: f32,
}

impl MusicLayer {
    #[must_use]
    pub fn new(name: impl Into<String>, clip: Arc<SoundData>, initial_gain: f32) -> Self {
        Self {
            name: name.into(),
            clip,
            initial_gain: initial_gain.clamp(0.0, 2.0),
        }
    }
}

/// Manages a group of sample-accurate synchronized looping music stems that smoothly fade in
/// and out in response to gameplay state changes (e.g. `"exploration"`, `"stealth"`, `"combat"`).
#[derive(Debug, Clone)]
pub struct InteractiveMusic {
    layers: Vec<MusicLayer>,
    loop_region: Option<LoopRegion>,
    state_mixes: BTreeMap<String, Vec<f32>>,
    active_voices: Vec<VoiceId>,
    current_state: Option<String>,
    priority: VoicePriority,
}

impl InteractiveMusic {
    /// Creates a new interactive music group from synchronized stem layers.
    #[must_use]
    pub fn new(layers: Vec<MusicLayer>, loop_region: Option<LoopRegion>) -> Self {
        Self {
            layers,
            loop_region,
            state_mixes: BTreeMap::new(),
            active_voices: Vec::new(),
            current_state: None,
            priority: VoicePriority(240),
        }
    }

    /// Defines the target per-layer linear gains for a named gameplay state.
    pub fn define_state(&mut self, state: impl Into<String>, layer_gains: Vec<f32>) {
        self.state_mixes.insert(state.into(), layer_gains);
    }

    /// Starts all layers on the **exact same `start_frame`** so every stem remains sample-locked.
    pub fn start(
        &mut self,
        engine: &mut AudioEngine,
        start_frame: u64,
    ) -> Result<&[VoiceId], AudioError> {
        self.stop(engine, Some(0.02))?;
        self.active_voices.clear();

        for layer in &self.layers {
            let vid = engine.alloc_voice_id();
            let mut params = PlayParams::new(vid);
            params.bus = BusId::Music;
            params.priority = self.priority;
            params.gain = layer.initial_gain;
            params.start_frame = start_frame;
            params.loop_region = self
                .loop_region
                .or_else(|| LoopRegion::new(0, layer.clip.frames() as u64));
            params.copy_markers_from(&layer.clip);
            engine.play_memory_with_params(Arc::clone(&layer.clip), params)?;
            self.active_voices.push(vid);
        }
        Ok(&self.active_voices)
    }

    /// Smoothly crossfades all layers to the gains defined for `state` over `fade_secs`.
    pub fn set_state(
        &mut self,
        engine: &mut AudioEngine,
        state: &str,
        fade_secs: f32,
    ) -> Result<(), AudioError> {
        let Some(gains) = self.state_mixes.get(state) else {
            return Err(AudioError::InvalidConfig(format!(
                "unknown interactive music state `{state}`"
            )));
        };
        let fade_frames =
            ((fade_secs.max(0.0) * engine.sample_rate() as f32).round() as u32).max(1);
        for (idx, &voice_id) in self.active_voices.iter().enumerate() {
            let target = gains.get(idx).copied().unwrap_or(0.0).clamp(0.0, 2.0);
            engine.set_voice_gain(voice_id, target, Some(fade_frames))?;
        }
        self.current_state = Some(state.to_string());
        Ok(())
    }

    /// Smoothly fades a single layer by index to `target_gain` over `fade_secs`.
    pub fn set_layer_gain(
        &self,
        engine: &mut AudioEngine,
        layer_index: usize,
        target_gain: f32,
        fade_secs: f32,
    ) -> Result<(), AudioError> {
        let Some(&voice_id) = self.active_voices.get(layer_index) else {
            return Err(AudioError::InvalidConfig(format!(
                "music layer index {layer_index} out of range"
            )));
        };
        let fade_frames =
            ((fade_secs.max(0.0) * engine.sample_rate() as f32).round() as u32).max(1);
        engine.set_voice_gain(voice_id, target_gain.clamp(0.0, 2.0), Some(fade_frames))
    }

    /// Smoothly stops all active music layers.
    pub fn stop(
        &mut self,
        engine: &mut AudioEngine,
        fade_secs: Option<f32>,
    ) -> Result<(), AudioError> {
        let fade_frames =
            fade_secs.map(|s| ((s.max(0.0) * engine.sample_rate() as f32).round() as u32).max(1));
        for voice_id in self.active_voices.drain(..) {
            engine.stop_voice(voice_id, fade_frames)?;
        }
        self.current_state = None;
        Ok(())
    }

    #[must_use]
    pub fn active_voices(&self) -> &[VoiceId] {
        &self.active_voices
    }

    #[must_use]
    pub fn current_state(&self) -> Option<&str> {
        self.current_state.as_deref()
    }
}

/// Musical time signature (`numerator / denominator`, e.g. `4/4`, `3/4`, `6/8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSignature {
    pub numerator: u32,
    pub denominator: u32,
}

impl TimeSignature {
    pub const FOUR_FOUR: Self = Self {
        numerator: 4,
        denominator: 4,
    };
    pub const THREE_FOUR: Self = Self {
        numerator: 3,
        denominator: 4,
    };
    pub const SIX_EIGHT: Self = Self {
        numerator: 6,
        denominator: 8,
    };

    #[must_use]
    pub const fn new(numerator: u32, denominator: u32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self::FOUR_FOUR
    }
}

/// Musical synchronization boundary on which a segment change or stinger lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncPoint {
    /// Execute immediately at `now_frame`.
    Immediate,
    /// Wait for the next musical beat boundary.
    #[default]
    NextBeat,
    /// Wait for the next bar downbeat.
    NextBar,
    /// Wait for the next subdivision grid boundary (`subdivisions_per_beat`, e.g. `4` = 16th notes).
    NextGrid { subdivisions_per_beat: u32 },
    /// Wait for the next crossing of a named timeline marker ID inside the active segment.
    NextMarker(u32),
}

/// How the outgoing and incoming music segments switch at the sync frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransitionMode {
    /// Sample-exact hard cut at `sync_frame` (`fade = 0`).
    #[default]
    Cut,
    /// Sample-exact simultaneous fade-out of outgoing and fade-in of incoming over `fade_frames`.
    Crossfade { fade_frames: u32 },
}

/// Optional bridging musical phrase inserted sample-exact between source and destination segments.
#[derive(Debug, Clone)]
pub struct BridgeSegment {
    pub clip: Arc<SoundData>,
    pub length_frames: u64,
    pub gain: f32,
}

/// Transition rule specifying how `MusicSystem` moves from one segment to another.
#[derive(Debug, Clone)]
pub struct TransitionRule {
    /// Source segment ID (`None` matches any source segment).
    pub from: Option<String>,
    /// Destination segment ID (`None` matches any destination segment).
    pub to: Option<String>,
    pub sync: SyncPoint,
    pub mode: TransitionMode,
    /// Optional one-shot stinger triggered sample-exact on the transition frame.
    pub stinger: Option<Arc<SoundData>>,
    /// Optional bridging phrase played between `sync_frame` and `sync_frame + bridge.length_frames`.
    pub bridge: Option<BridgeSegment>,
    /// If `true`, starts the destination segment at the matching elapsed offset inside the bar/segment.
    pub match_position: bool,
}

impl Default for TransitionRule {
    fn default() -> Self {
        Self {
            from: None,
            to: None,
            sync: SyncPoint::NextBar,
            mode: TransitionMode::Cut,
            stinger: None,
            bridge: None,
            match_position: false,
        }
    }
}

/// One synchronized stem layer inside a [`MusicSegment`], optionally driven by a vertical parameter.
#[derive(Debug, Clone)]
pub struct MusicSegmentLayer {
    pub name: String,
    pub clip: Arc<SoundData>,
    pub base_gain: f32,
    /// Optional `(param_name, gain_curve)` driving this layer's linear multiplier (`0.0..=2.0`).
    pub param_curve: Option<(String, ParamCurve)>,
}

impl MusicSegmentLayer {
    #[must_use]
    pub fn new(name: impl Into<String>, clip: Arc<SoundData>, base_gain: f32) -> Self {
        Self {
            name: name.into(),
            clip,
            base_gain: base_gain.clamp(0.0, 2.0),
            param_curve: None,
        }
    }

    #[must_use]
    pub fn with_param_curve(mut self, param_name: impl Into<String>, curve: ParamCurve) -> Self {
        self.param_curve = Some((param_name.into(), curve));
        self
    }
}

/// Musical segment with tempo, time signature, exact loop length, markers, and vertical layers.
#[derive(Debug, Clone)]
pub struct MusicSegment {
    pub id: String,
    /// Quarter-note tempo in beats per minute (`> 0.0`).
    pub bpm: f64,
    pub time_sig: TimeSignature,
    /// Exact loop/segment duration in samples at the engine sample rate.
    pub length_frames: u64,
    pub layers: Vec<MusicSegmentLayer>,
    pub markers: Vec<MarkerPoint>,
}

impl MusicSegment {
    /// Creates a looping musical segment from synchronized stem layers.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        bpm: f64,
        time_sig: TimeSignature,
        length_frames: u64,
        layers: Vec<MusicSegmentLayer>,
    ) -> Self {
        let mut markers = Vec::new();
        for layer in &layers {
            for m in layer.clip.markers() {
                markers.push(MarkerPoint {
                    id: m.id,
                    frame: m.frame,
                });
            }
        }
        Self {
            id: id.into(),
            bpm: bpm.clamp(20.0, 400.0),
            time_sig: TimeSignature {
                numerator: time_sig.numerator.max(1),
                denominator: time_sig.denominator.max(1),
            },
            length_frames: length_frames.max(1),
            layers,
            markers,
        }
    }

    /// Adds an explicit timeline marker at sample `frame` inside the segment.
    pub fn add_marker(&mut self, id: u32, frame: u64) {
        self.markers.push(MarkerPoint { id, frame });
    }

    /// Exact mixer sample frame of grid tick `tick_index` relative to `origin_frame`
    /// (`subdivisions_per_beat = 1` for beats, `4` for 16th-note grid in 4/4).
    /// Computed directly from `tick_index` so cumulative drift over arbitrary durations is 0.
    #[must_use]
    pub fn grid_to_frame(
        &self,
        origin_frame: u64,
        sample_rate: u32,
        subdivisions_per_beat: u32,
        tick_index: u64,
    ) -> u64 {
        let denom = f64::from(self.time_sig.denominator.max(1));
        let subdiv = f64::from(subdivisions_per_beat.max(1));
        let secs_per_tick = (60.0 / self.bpm) * (4.0 / (denom * subdiv));
        let offset = ((tick_index as f64) * secs_per_tick * f64::from(sample_rate)).round() as u64;
        origin_frame.saturating_add(offset)
    }

    /// Exact mixer sample frame of musical beat `beat_index` relative to `origin_frame`.
    #[must_use]
    pub fn beat_to_frame(&self, origin_frame: u64, sample_rate: u32, beat_index: u64) -> u64 {
        self.grid_to_frame(origin_frame, sample_rate, 1, beat_index)
    }

    /// Exact mixer sample frame of bar downbeat `bar_index` relative to `origin_frame`.
    #[must_use]
    pub fn bar_to_frame(&self, origin_frame: u64, sample_rate: u32, bar_index: u64) -> u64 {
        let beat_index = bar_index.saturating_mul(u64::from(self.time_sig.numerator.max(1)));
        self.beat_to_frame(origin_frame, sample_rate, beat_index)
    }

    /// Computes the exact next sample frame `>= now_frame` matching `sync`, with zero cumulative
    /// drift over arbitrary playback lengths.
    #[must_use]
    pub fn next_sync_frame(
        &self,
        origin_frame: u64,
        sample_rate: u32,
        now_frame: u64,
        sync: SyncPoint,
    ) -> u64 {
        if now_frame <= origin_frame {
            return origin_frame;
        }
        let elapsed = now_frame - origin_frame;
        match sync {
            SyncPoint::Immediate => now_frame,
            SyncPoint::NextBeat => self.next_tick_frame(origin_frame, sample_rate, 1, 1, elapsed),
            SyncPoint::NextBar => self.next_tick_frame(
                origin_frame,
                sample_rate,
                1,
                self.time_sig.numerator.max(1),
                elapsed,
            ),
            SyncPoint::NextGrid {
                subdivisions_per_beat,
            } => self.next_tick_frame(
                origin_frame,
                sample_rate,
                subdivisions_per_beat.max(1),
                1,
                elapsed,
            ),
            SyncPoint::NextMarker(marker_id) => {
                let len = self.length_frames.max(1);
                let cycle = elapsed / len;
                let pos_in_cycle = elapsed % len;
                let mut best: Option<u64> = None;
                for m in &self.markers {
                    if m.id != marker_id {
                        continue;
                    }
                    let mf = m.frame % len;
                    let cand = if mf >= pos_in_cycle {
                        origin_frame + cycle * len + mf
                    } else {
                        origin_frame + (cycle + 1) * len + mf
                    };
                    best = Some(match best {
                        Some(cur) => cur.min(cand),
                        None => cand,
                    });
                }
                best.unwrap_or(now_frame)
            }
        }
    }

    fn next_tick_frame(
        &self,
        origin_frame: u64,
        sample_rate: u32,
        subdivisions_per_beat: u32,
        step_ticks: u32,
        elapsed: u64,
    ) -> u64 {
        let denom = f64::from(self.time_sig.denominator.max(1));
        let subdiv = f64::from(subdivisions_per_beat.max(1));
        let step = u64::from(step_ticks.max(1));
        let samples_per_step =
            (60.0 / self.bpm) * (4.0 / (denom * subdiv)) * (step as f64) * f64::from(sample_rate);
        let mut idx = ((elapsed as f64) / samples_per_step).floor().max(0.0) as u64;
        let target = origin_frame + elapsed;
        // Refine by +/-1 step against exact `grid_to_frame` to eliminate any boundary rounding error.
        while idx > 0
            && self.grid_to_frame(
                origin_frame,
                sample_rate,
                subdivisions_per_beat,
                (idx - 1) * step,
            ) >= target
        {
            idx -= 1;
        }
        while self.grid_to_frame(origin_frame, sample_rate, subdivisions_per_beat, idx * step)
            < target
        {
            idx += 1;
        }
        self.grid_to_frame(origin_frame, sample_rate, subdivisions_per_beat, idx * step)
    }
}

/// Playback order for a [`MusicPlaylist`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistMode {
    /// Play entries in order and stop after the last entry.
    Sequential,
    /// Repeat entries in order indefinitely.
    #[default]
    Loop,
    /// Choose random entries deterministically without immediate repeats.
    RandomNoRepeat,
}

/// Ordered or randomized playlist of [`MusicSegment`] IDs.
#[derive(Debug, Clone)]
pub struct MusicPlaylist {
    pub entries: Vec<String>,
    pub mode: PlaylistMode,
}

impl MusicPlaylist {
    #[must_use]
    pub fn new(entries: Vec<String>, mode: PlaylistMode) -> Self {
        Self { entries, mode }
    }
}

struct ActiveSegmentState {
    id: String,
    origin_frame: u64,
    /// Where it stops, at the end of a playlist.
    ends_at: Option<u64>,
    voices: Vec<(usize, VoiceId)>,
}

struct ScheduledTransition {
    to_id: String,
    dest_start_frame: u64,
    dest_origin_frame: u64,
    dest_voices: Vec<(usize, VoiceId)>,
}

struct ActivePlaylist {
    playlist: MusicPlaylist,
    current_index: usize,
    next_boundary_frame: u64,
}

/// Sample-exact interactive music controller with tempo/time-signature sync, transition rules,
/// stingers, bridging segments, matching-position switches, vertical parameter layers, and
/// playlists.
pub struct MusicSystem {
    sample_rate: u32,
    segments: BTreeMap<String, MusicSegment>,
    rules: Vec<TransitionRule>,
    default_rule: TransitionRule,
    params: BTreeMap<String, f32>,
    active: Option<ActiveSegmentState>,
    pending: Option<ScheduledTransition>,
    playlist: Option<ActivePlaylist>,
    rng: DeterministicRng,
    priority: VoicePriority,
}

impl MusicSystem {
    #[must_use]
    pub fn new(sample_rate: u32, seed: u64) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000),
            segments: BTreeMap::new(),
            rules: Vec::new(),
            default_rule: TransitionRule::default(),
            params: BTreeMap::new(),
            active: None,
            pending: None,
            playlist: None,
            rng: DeterministicRng::seeded(seed),
            priority: VoicePriority(245),
        }
    }

    pub fn add_segment(&mut self, segment: MusicSegment) {
        self.segments.insert(segment.id.clone(), segment);
    }

    /// Forgets a segment that is not [in use](Self::in_use).
    pub fn remove_segment(&mut self, id: &str) {
        if !self.in_use().any(|used| used == id) {
            self.segments.remove(id);
        }
    }

    /// The segments that play, that come next, and all of the playlist.
    pub fn in_use(&self) -> impl Iterator<Item = &str> {
        let active = self.active.iter().map(|active| &active.id);
        let pending = self.pending.iter().map(|pending| &pending.to_id);
        let lists = self.playlist.iter();
        let listed = lists.flat_map(|list| &list.playlist.entries);
        active.chain(pending).chain(listed).map(String::as_str)
    }

    /// Puts an edited segment in place of the one with its name. If that plays and has the same
    /// sounds and length, it goes on, as loud as the new one says. Returns `false` if it has to
    /// start again to be heard as it is now.
    pub fn follow_segment(
        &mut self,
        segment: MusicSegment,
        fade_frames: Option<u32>,
        engine: &mut AudioEngine,
    ) -> Result<bool, AudioError> {
        let active = self.active.iter().map(|a| (&a.id, &a.voices));
        let pending = self.pending.iter().map(|p| (&p.to_id, &p.dest_voices));
        let playing: Vec<_> = active
            .chain(pending)
            .filter(|(id, _)| **id == segment.id)
            .flat_map(|(_, voices)| voices.iter().copied())
            .collect();
        let old = self.segments.get(&segment.id);
        let goes_on = playing.is_empty()
            || old.is_some_and(|old| {
                old.length_frames == segment.length_frames
                    && old.layers.len() == segment.layers.len()
                    && (old.layers.iter().zip(&segment.layers))
                        .all(|(old, new)| Arc::ptr_eq(&old.clip, &new.clip))
            });
        if goes_on {
            for (layer, voice) in playing {
                let gain = self.eval_layer_gain(&segment.layers[layer]);
                engine.set_voice_gain(voice, gain, fade_frames)?;
            }
        }
        self.segments.insert(segment.id.clone(), segment);
        Ok(goes_on)
    }

    /// The segment that plays and how many frames of it have passed.
    #[must_use]
    pub fn position(&self, now_frame: u64) -> Option<(&str, u64)> {
        let active = self.active.as_ref()?;
        let length = self.segments.get(&active.id)?.length_frames.max(1);
        let passed = now_frame.saturating_sub(active.origin_frame);
        Some((&active.id, passed % length))
    }

    /// The segment that comes next, and the frame it starts at.
    #[must_use]
    pub fn next(&self) -> Option<(&str, u64)> {
        let next = self.pending.as_ref()?;
        Some((&next.to_id, next.dest_start_frame))
    }

    /// Forgets all rules that were added.
    pub fn clear_transition_rules(&mut self) {
        self.rules.clear();
    }

    pub fn add_transition_rule(&mut self, rule: TransitionRule) {
        self.rules.push(rule);
    }

    pub fn set_default_transition(&mut self, rule: TransitionRule) {
        self.default_rule = rule;
    }

    #[must_use]
    pub fn current_segment_id(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.id.as_str())
    }

    /// Sets a named vertical music parameter and smoothly updates all active (and scheduled)
    /// segment layers bound to it.
    pub fn set_param(
        &mut self,
        name: impl Into<String>,
        value: f32,
        fade_frames: Option<u32>,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        self.params.insert(name.into(), value);
        if let Some(ref active) = self.active
            && let Some(seg) = self.segments.get(&active.id)
        {
            for &(layer_idx, vid) in &active.voices {
                let g = self.eval_layer_gain(&seg.layers[layer_idx]);
                engine.set_voice_gain(vid, g, fade_frames)?;
            }
        }
        if let Some(ref pending) = self.pending
            && let Some(seg) = self.segments.get(&pending.to_id)
        {
            for &(layer_idx, vid) in &pending.dest_voices {
                let g = self.eval_layer_gain(&seg.layers[layer_idx]);
                engine.set_voice_gain(vid, g, fade_frames)?;
            }
        }
        Ok(())
    }

    /// Starts playing `segment_id` immediately at exact sample `start_frame`.
    pub fn play_segment(
        &mut self,
        segment_id: &str,
        start_frame: u64,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        self.playlist = None;
        self.cancel_pending(engine)?;
        if let Some(old) = self.active.take() {
            for (_, vid) in old.voices {
                engine.stop_voice_at(vid, start_frame, Some(0))?;
            }
        }
        let voices = self.spawn_segment_voices(segment_id, start_frame, 0, 0, true, engine)?;
        self.active = Some(ActiveSegmentState {
            id: segment_id.to_string(),
            origin_frame: start_frame,
            ends_at: None,
            voices,
        });
        Ok(())
    }

    /// Starts playing a [`MusicPlaylist`] at `start_frame`, scheduling transitions seamlessly at
    /// each segment's exact musical end boundary when [`Self::update`] runs.
    pub fn start_playlist(
        &mut self,
        playlist: MusicPlaylist,
        start_frame: u64,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        if playlist.entries.is_empty() {
            return Err(AudioError::InvalidConfig("playlist is empty".into()));
        }
        let first_idx = if playlist.mode == PlaylistMode::RandomNoRepeat {
            (self.rng.next_u64() as usize) % playlist.entries.len()
        } else {
            0
        };
        let first_id = playlist.entries[first_idx].clone();
        let first_len = self
            .segments
            .get(&first_id)
            .ok_or_else(|| AudioError::InvalidConfig(format!("unknown segment `{first_id}`")))?
            .length_frames;

        self.play_segment(&first_id, start_frame, engine)?;
        // Stop first segment right at its musical end boundary if playlist is non-looping single-shot,
        // or let `update()` schedule the next entry ahead of `next_boundary_frame`.
        self.playlist = Some(ActivePlaylist {
            playlist,
            current_index: first_idx,
            next_boundary_frame: start_frame.saturating_add(first_len),
        });
        Ok(())
    }

    /// Stops active and pending music cleanly with an optional fade in frames.
    pub fn stop(
        &mut self,
        fade_frames: Option<u32>,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        self.playlist = None;
        self.cancel_pending(engine)?;
        if let Some(old) = self.active.take() {
            for (_, vid) in old.voices {
                engine.stop_voice(vid, fade_frames)?;
            }
        }
        Ok(())
    }

    /// Triggers a one-shot musical stinger synced to the active segment's musical grid (or
    /// immediately at `now_frame` if no segment is playing).
    pub fn trigger_stinger(
        &mut self,
        clip: Arc<SoundData>,
        sync: SyncPoint,
        gain: f32,
        now_frame: u64,
        engine: &mut AudioEngine,
    ) -> Result<u64, AudioError> {
        let sync_frame = if let Some(ref active) = self.active
            && let Some(seg) = self.segments.get(&active.id)
        {
            seg.next_sync_frame(active.origin_frame, self.sample_rate, now_frame, sync)
        } else {
            now_frame
        };
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.bus = BusId::Music;
        p.priority = VoicePriority(250);
        p.gain = gain.clamp(0.0, 4.0);
        p.start_frame = sync_frame;
        engine.play_memory_with_params(clip, p)?;
        Ok(sync_frame)
    }

    /// Schedules a musical transition to `dest_id` using the highest-specificity matching
    /// [`TransitionRule`], returning the exact sample frame on which the transition begins.
    pub fn request_segment(
        &mut self,
        dest_id: &str,
        now_frame: u64,
        engine: &mut AudioEngine,
    ) -> Result<u64, AudioError> {
        self.request_segment_with_override(dest_id, now_frame, None, None, None, engine)
    }

    /// Like [`Self::request_segment`], with optional per-call overrides for sync point, crossfade
    /// frames, and stinger clip.
    pub fn request_segment_with_override(
        &mut self,
        dest_id: &str,
        now_frame: u64,
        sync_override: Option<SyncPoint>,
        fade_override: Option<u32>,
        stinger_override: Option<Arc<SoundData>>,
        engine: &mut AudioEngine,
    ) -> Result<u64, AudioError> {
        self.playlist = None;
        let dest_seg = self
            .segments
            .get(dest_id)
            .ok_or_else(|| AudioError::InvalidConfig(format!("unknown segment `{dest_id}`")))?
            .clone();

        let Some(ref active) = self.active else {
            let fade_in = fade_override.unwrap_or(0);
            self.cancel_pending(engine)?;
            let voices = self.spawn_segment_voices(dest_id, now_frame, 0, fade_in, true, engine)?;
            self.active = Some(ActiveSegmentState {
                id: dest_id.to_string(),
                origin_frame: now_frame,
                ends_at: None,
                voices,
            });
            if let Some(stinger_clip) = stinger_override {
                let svid = engine.alloc_voice_id();
                let mut sp = PlayParams::new(svid);
                sp.bus = BusId::Music;
                sp.priority = VoicePriority(250);
                sp.start_frame = now_frame;
                engine.play_memory_with_params(stinger_clip, sp)?;
            }
            return Ok(now_frame);
        };

        let src_seg = self
            .segments
            .get(&active.id)
            .ok_or_else(|| AudioError::InvalidConfig(format!("unknown segment `{}`", active.id)))?
            .clone();
        let mut rule = self.find_rule(&active.id, dest_id).clone();
        if let Some(sync) = sync_override {
            rule.sync = sync;
        }
        if let Some(fade_frames) = fade_override {
            rule.mode = if fade_frames == 0 {
                TransitionMode::Cut
            } else {
                TransitionMode::Crossfade { fade_frames }
            };
        }
        if let Some(stinger) = stinger_override {
            rule.stinger = Some(stinger);
        }
        let sync_frame =
            src_seg.next_sync_frame(active.origin_frame, self.sample_rate, now_frame, rule.sync);

        let (stop_fade, start_fade) = match rule.mode {
            TransitionMode::Cut => (0u32, 0u32),
            TransitionMode::Crossfade { fade_frames } => (fade_frames, fade_frames),
        };

        // Schedule exact stop on outgoing voices at `sync_frame`.
        for &(_, vid) in &active.voices {
            engine.stop_voice_at(vid, sync_frame, Some(stop_fade))?;
        }

        // Schedule optional stinger sample-exact at `sync_frame`.
        if let Some(ref stinger_clip) = rule.stinger {
            let svid = engine.alloc_voice_id();
            let mut sp = PlayParams::new(svid);
            sp.bus = BusId::Music;
            sp.priority = VoicePriority(250);
            sp.start_frame = sync_frame;
            engine.play_memory_with_params(Arc::clone(stinger_clip), sp)?;
        }

        // Schedule optional bridging segment at `sync_frame`; destination follows immediately after.
        let dest_start_frame = if let Some(ref bridge) = rule.bridge {
            let bvid = engine.alloc_voice_id();
            let mut bp = PlayParams::new(bvid);
            bp.bus = BusId::Music;
            bp.priority = self.priority;
            bp.gain = bridge.gain.clamp(0.0, 2.0);
            bp.start_frame = sync_frame;
            bp.fade_in_frames = start_fade;
            engine.play_memory_with_params(Arc::clone(&bridge.clip), bp)?;
            let bridge_end = sync_frame.saturating_add(bridge.length_frames);
            engine.stop_voice_at(bvid, bridge_end, Some(0))?;
            bridge_end
        } else {
            sync_frame
        };

        // Compute destination start offset for `match_position` transitions.
        let (start_offset, dest_origin) = if rule.match_position {
            let elapsed_in_src = sync_frame.saturating_sub(active.origin_frame);
            let offset = elapsed_in_src % dest_seg.length_frames.max(1);
            (offset, dest_start_frame.saturating_sub(offset))
        } else {
            (0, dest_start_frame)
        };

        let dest_fade_in = if rule.bridge.is_some() { 0 } else { start_fade };
        let dest_voices = self.spawn_segment_voices(
            dest_id,
            dest_start_frame,
            start_offset,
            dest_fade_in,
            true,
            engine,
        )?;

        self.cancel_pending(engine)?;
        if dest_start_frame <= now_frame {
            self.active = Some(ActiveSegmentState {
                id: dest_id.to_string(),
                origin_frame: dest_origin,
                ends_at: None,
                voices: dest_voices,
            });
        } else {
            self.pending = Some(ScheduledTransition {
                to_id: dest_id.to_string(),
                dest_start_frame,
                dest_origin_frame: dest_origin,
                dest_voices,
            });
        }

        Ok(sync_frame)
    }

    /// Advances scheduled transitions and playlists relative to `now_frame` (call before rendering
    /// blocks so upcoming playlist transitions are scheduled sample-exact before their boundary).
    pub fn update(
        &mut self,
        now_frame: u64,
        lookahead_frames: u64,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        if let Some(ref pend) = self.pending
            && now_frame >= pend.dest_start_frame
        {
            let p = self.pending.take().unwrap();
            self.active = Some(ActiveSegmentState {
                id: p.to_id,
                origin_frame: p.dest_origin_frame,
                ends_at: None,
                voices: p.dest_voices,
            });
        }

        let ended =
            |active: &ActiveSegmentState| active.ends_at.is_some_and(|end| now_frame >= end);
        if self.active.as_ref().is_some_and(ended) {
            self.active = None;
        }

        // Schedule next playlist entry sample-exact before `next_boundary_frame`.
        let schedule_next = self.playlist.as_ref().is_some_and(|pl| {
            self.pending.is_none()
                && now_frame.saturating_add(lookahead_frames) >= pl.next_boundary_frame
        });
        if schedule_next {
            let boundary = self.playlist.as_ref().unwrap().next_boundary_frame;
            let next_idx_opt = {
                let pl = self.playlist.as_ref().unwrap();
                let n = pl.playlist.entries.len();
                match pl.playlist.mode {
                    PlaylistMode::Sequential => {
                        if pl.current_index + 1 < n {
                            Some(pl.current_index + 1)
                        } else {
                            None
                        }
                    }
                    PlaylistMode::Loop => Some((pl.current_index + 1) % n),
                    PlaylistMode::RandomNoRepeat => {
                        if n <= 1 {
                            Some(0)
                        } else {
                            let r = (self.rng.next_u64() as usize) % (n - 1);
                            Some(if r >= pl.current_index { r + 1 } else { r })
                        }
                    }
                }
            };

            // Stop current segment voices sample-exact at `boundary`.
            if let Some(active) = &mut self.active {
                for &(_, vid) in &active.voices {
                    engine.stop_voice_at(vid, boundary, Some(0))?;
                }
                active.ends_at = Some(boundary);
            }

            if let Some(next_idx) = next_idx_opt {
                let next_id = self.playlist.as_ref().unwrap().playlist.entries[next_idx].clone();
                let next_len = self
                    .segments
                    .get(&next_id)
                    .ok_or_else(|| {
                        AudioError::InvalidConfig(format!("unknown segment `{next_id}`"))
                    })?
                    .length_frames;
                let dest_voices =
                    self.spawn_segment_voices(&next_id, boundary, 0, 0, true, engine)?;
                self.pending = Some(ScheduledTransition {
                    to_id: next_id,
                    dest_start_frame: boundary,
                    dest_origin_frame: boundary,
                    dest_voices,
                });
                let pl = self.playlist.as_mut().unwrap();
                pl.current_index = next_idx;
                pl.next_boundary_frame = boundary.saturating_add(next_len);
            } else {
                self.playlist = None;
            }
        }

        Ok(())
    }

    fn cancel_pending(&mut self, engine: &mut AudioEngine) -> Result<(), AudioError> {
        if let Some(pend) = self.pending.take() {
            for (_, vid) in pend.dest_voices {
                engine.stop_voice(vid, Some(0))?;
            }
        }
        Ok(())
    }

    fn find_rule(&self, from: &str, to: &str) -> &TransitionRule {
        // Specificity order: exact (from, to) > (from, any) > (any, to) > (any, any) > default.
        let mut best: Option<(u8, &TransitionRule)> = None;
        for r in &self.rules {
            let f_ok = r.from.as_deref().is_none_or(|f| f == from);
            let t_ok = r.to.as_deref().is_none_or(|t| t == to);
            if !f_ok || !t_ok {
                continue;
            }
            let score = u8::from(r.from.is_some()) * 2 + u8::from(r.to.is_some());
            if best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, r));
            }
        }
        best.map_or(&self.default_rule, |(_, r)| r)
    }

    fn eval_layer_gain(&self, layer: &MusicSegmentLayer) -> f32 {
        let mult = if let Some((ref pname, ref curve)) = layer.param_curve {
            let v = self.params.get(pname).copied().unwrap_or(0.0);
            curve.evaluate(v).clamp(0.0, 2.0)
        } else {
            1.0
        };
        (layer.base_gain * mult).clamp(0.0, 2.0)
    }

    fn spawn_segment_voices(
        &self,
        segment_id: &str,
        start_frame: u64,
        start_offset_frames: u64,
        fade_in_frames: u32,
        looping: bool,
        engine: &mut AudioEngine,
    ) -> Result<Vec<(usize, VoiceId)>, AudioError> {
        let seg = self
            .segments
            .get(segment_id)
            .ok_or_else(|| AudioError::InvalidConfig(format!("unknown segment `{segment_id}`")))?;
        let mut voices = Vec::with_capacity(seg.layers.len());
        for (idx, layer) in seg.layers.iter().enumerate() {
            let vid = engine.alloc_voice_id();
            let mut p = PlayParams::new(vid);
            p.bus = BusId::Music;
            p.priority = self.priority;
            p.gain = self.eval_layer_gain(layer);
            p.start_frame = start_frame;
            p.start_offset_frames = start_offset_frames % layer.clip.frames().max(1) as u64;
            p.fade_in_frames = fade_in_frames;
            if looping {
                p.loop_region =
                    LoopRegion::new(0, seg.length_frames.min(layer.clip.frames() as u64));
            }
            p.copy_markers_from(&layer.clip);
            engine.play_memory_with_params(Arc::clone(&layer.clip), p)?;
            voices.push((idx, vid));
        }
        Ok(voices)
    }
}
