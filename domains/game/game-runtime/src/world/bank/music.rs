//! Music as `game-audio` plays it, from what a bank says and sounds that have been read.

use std::sync::Arc;

use game_audio::{
    BridgeSegment, MusicSegment, MusicSegmentLayer, SoundData, TransitionMode, TransitionRule,
};

use super::{MusicSegmentDef, MusicTransitionDef};

impl MusicSegmentDef {
    /// For an engine with this sample rate, whose frames the bars are counted
    /// in. `None` as long as a sound is missing.
    pub fn piece(
        &self,
        sample_rate: u32,
        clip: impl Fn(&str) -> Option<Arc<SoundData>>,
    ) -> Option<MusicSegment> {
        let layers = self.layers.iter().map(|def| {
            let layer = MusicSegmentLayer::new(
                def.name.clone(),
                clip(&def.sound)?.at_rate(sample_rate, true),
                def.gain,
            );
            Some(match &def.param_curve {
                Some((param, curve)) => layer.with_param_curve(param.clone(), curve.clone()),
                None => layer,
            })
        });
        let layers = layers.collect::<Option<Vec<_>>>()?;
        let first = layers.first()?.clip.frames() as u64;
        let length = self.length_frames.unwrap_or(first).max(1);
        let mut piece = MusicSegment::new(self.id.clone(), self.bpm, self.time_sig, length, layers);
        piece.markers.extend(self.markers.iter().copied());
        Some(piece)
    }
}

impl MusicTransitionDef {
    /// Sounds that are missing are left out.
    pub fn rule(
        &self,
        sample_rate: u32,
        clip: impl Fn(&str) -> Option<Arc<SoundData>>,
    ) -> TransitionRule {
        let bridge = self.bridge.as_ref().and_then(|(sound, gain)| {
            let clip = clip(sound)?.at_rate(sample_rate, false);
            Some(BridgeSegment {
                length_frames: clip.frames() as u64,
                clip,
                gain: *gain,
            })
        });
        TransitionRule {
            from: self.from.clone(),
            to: self.to.clone(),
            sync: self.sync,
            mode: match (self.fade_secs * sample_rate as f32).round() as u32 {
                0 => TransitionMode::Cut,
                fade_frames => TransitionMode::Crossfade { fade_frames },
            },
            stinger: self.stinger.as_deref().and_then(clip),
            bridge,
            match_position: self.match_position,
        }
    }
}
