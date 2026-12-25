//! Interactive layered music controller with sample-accurate synchronized stems and smooth
//! game-state crossfades.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::decode::SoundData;
use crate::effects::BusId;
use crate::engine::AudioEngine;
use crate::error::AudioError;
use crate::resampler::LoopRegion;
use crate::voice::{PlayParams, VoiceId, VoicePriority};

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
