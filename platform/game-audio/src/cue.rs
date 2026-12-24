//! Randomized sound cues with weighted variation selection, no-immediate-repeat, and
//! deterministic seeded pitch/gain randomization.

use std::sync::Arc;

use crate::decode::SoundData;
use crate::effects::{BusId, db_to_linear};
use crate::resampler::LoopRegion;
use crate::spatial::Source3D;
use crate::voice::{PlayParams, VoiceId, VoicePriority};

/// Deterministic fast `SplitMix64` PRNG (no external crate required, bit-identical across runs).
#[derive(Debug, Clone, Copy)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    #[must_use]
    pub const fn seeded(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a uniform float in `[0.0, 1.0)`.
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1_u32 << 24) as f32)
    }

    /// Returns a uniform float in `[min, max]`.
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        if max <= min {
            min
        } else {
            min + (max - min) * self.next_f32()
        }
    }
}

/// One candidate clip inside a [`SoundCue`].
#[derive(Debug, Clone)]
pub struct SoundVariation {
    pub clip: Arc<SoundData>,
    /// Positive selection weight (default `1.0`).
    pub weight: f32,
    /// Per-variation linear gain multiplier.
    pub gain_scale: f32,
    /// Per-variation pitch multiplier.
    pub pitch_scale: f32,
}

impl SoundVariation {
    #[must_use]
    pub fn new(clip: Arc<SoundData>) -> Self {
        Self {
            clip,
            weight: 1.0,
            gain_scale: 1.0,
            pitch_scale: 1.0,
        }
    }

    #[must_use]
    pub const fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight;
        self
    }
}

/// Chosen variation and randomized parameters produced by [`SoundCue::resolve`].
#[derive(Debug, Clone)]
pub struct ResolvedCue {
    pub variation_index: usize,
    pub clip: Arc<SoundData>,
    pub params: PlayParams,
}

/// Sound cue combining multiple weighted variations with randomized pitch and gain ranges.
#[derive(Debug, Clone)]
pub struct SoundCue {
    pub variations: Vec<SoundVariation>,
    pub bus: BusId,
    pub priority: VoicePriority,
    /// Base linear gain before variation and random dB offset.
    pub base_gain: f32,
    /// Random gain offset range in dB (`(min_db, max_db)`, e.g. `(-2.0, 1.0)`).
    pub gain_jitter_db: (f32, f32),
    /// Random pitch range in semitones (`(min_st, max_st)`, e.g. `(-1.5, 1.5)`).
    pub pitch_jitter_semitones: (f32, f32),
    /// Optional loop region applied to played variations.
    pub loop_region: Option<LoopRegion>,
    /// When `true` and `variations.len() > 1`, avoids picking the exact same variation twice in a row.
    pub avoid_repeat: bool,
    last_index: Option<usize>,
}

impl SoundCue {
    #[must_use]
    pub fn new(variations: Vec<SoundVariation>) -> Self {
        Self {
            variations,
            bus: BusId::Effects,
            priority: VoicePriority::default(),
            base_gain: 1.0,
            gain_jitter_db: (0.0, 0.0),
            pitch_jitter_semitones: (0.0, 0.0),
            loop_region: None,
            avoid_repeat: true,
            last_index: None,
        }
    }

    /// Selects a weighted variation and computes randomized [`PlayParams`] using `rng`.
    pub fn resolve(
        &mut self,
        voice_id: VoiceId,
        start_frame: u64,
        spatial: Option<Source3D>,
        rng: &mut DeterministicRng,
    ) -> Option<ResolvedCue> {
        if self.variations.is_empty() {
            return None;
        }

        let skip_idx = if self.avoid_repeat && self.variations.len() > 1 {
            self.last_index
        } else {
            None
        };

        let mut total_w = 0.0_f32;
        for (i, v) in self.variations.iter().enumerate() {
            if Some(i) == skip_idx {
                continue;
            }
            if v.weight.is_finite() && v.weight > 0.0 {
                total_w += v.weight;
            }
        }

        let chosen_idx = if total_w <= 0.0 {
            0
        } else {
            let mut r = rng.next_f32() * total_w;
            let mut pick = 0;
            for (i, v) in self.variations.iter().enumerate() {
                if Some(i) == skip_idx {
                    continue;
                }
                let w = if v.weight.is_finite() && v.weight > 0.0 {
                    v.weight
                } else {
                    0.0
                };
                if r < w {
                    pick = i;
                    break;
                }
                r -= w;
                pick = i;
            }
            pick
        };

        self.last_index = Some(chosen_idx);
        let var = &self.variations[chosen_idx];
        let jitter_db = rng.range_f32(self.gain_jitter_db.0, self.gain_jitter_db.1);
        let jitter_st = rng.range_f32(self.pitch_jitter_semitones.0, self.pitch_jitter_semitones.1);
        let pitch_mult = 2.0_f32.powf(jitter_st / 12.0);

        let mut params = PlayParams::new(voice_id);
        params.bus = self.bus;
        params.priority = self.priority;
        params.gain = (self.base_gain * var.gain_scale * db_to_linear(jitter_db)).max(0.0);
        params.pitch = (var.pitch_scale * pitch_mult).clamp(0.0625, 16.0);
        params.start_frame = start_frame;
        params.loop_region = self.loop_region;
        params.spatial = spatial;
        params.copy_markers_from(&var.clip);

        Some(ResolvedCue {
            variation_index: chosen_idx,
            clip: Arc::clone(&var.clip),
            params,
        })
    }
}
