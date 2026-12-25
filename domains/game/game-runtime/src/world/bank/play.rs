//! Carries out what a bank says about music and the mixer, in games and in the editor.

use std::sync::Arc;

use game_audio::{AudioEngine, AudioError, MusicPlaylist, MusicSystem, SoundData, SyncPoint};

use super::{MusicBank, SnapshotDef};

/// The parts of the mixer that sounds go through. The first one has all others in it.
pub const BUSES: [&str; 5] = ["master", "music", "effects", "voice", "interface"];

/// Frames in which layers follow a state, so that they do not click.
const FADE: u32 = 480;

/// How music starts, where that is not left to the transitions of the bank.
#[derive(Clone, Default)]
pub struct MusicStart {
    pub sync: Option<SyncPoint>,
    pub fade_frames: Option<u32>,
    pub stinger: Option<Arc<SoundData>>,
}

impl MusicBank {
    /// The segments that a state, a playlist or a segment plays.
    pub fn segments_of(&self, name: &str) -> Vec<String> {
        if let Some(state) = self.states.get(name) {
            if let Some(segment) = &state.segment {
                return vec![segment.clone()];
            }
            let list = state.playlist.as_ref();
            let list = list.and_then(|name| self.playlists.get(name));
            return list.map_or_else(Vec::new, |list| list.segments.clone());
        }
        if let Some(list) = self.playlists.get(name) {
            return list.segments.clone();
        }
        let segment = self.segments.get(name);
        segment
            .map(|segment| segment.id.clone())
            .into_iter()
            .collect()
    }

    /// Plays the state, playlist or segment with this name. `system` has to know its segments.
    pub fn play(
        &self,
        name: &str,
        how: MusicStart,
        system: &mut MusicSystem,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let now = engine.frame();
        let mut segment = self.segments.get_key_value(name).map(|(name, _)| name);
        let mut list = self.playlists.get(name);
        if let Some(state) = self.states.get(name) {
            for (param, value) in &state.params {
                let fade = how.fade_frames.or(Some(FADE));
                system.set_param(param.clone(), *value, fade, engine)?;
            }
            // One that plays already, or is about to, goes on.
            let plays = system.next().map(|(name, _)| name);
            let plays = plays.or(system.current_segment_id());
            let wanted = state.segment.as_ref();
            segment = wanted.filter(|name| plays != Some(name.as_str()));
            let wanted = state.playlist.as_ref().filter(|_| wanted.is_none());
            list = wanted.and_then(|name| self.playlists.get(name));
        }
        if let Some(list) = list {
            let list = MusicPlaylist::new(list.segments.clone(), list.mode);
            return system.start_playlist(list, now, engine);
        }
        if let Some(segment) = segment {
            let MusicStart {
                sync,
                fade_frames,
                stinger,
            } = how;
            system.request_segment_with_override(
                segment,
                now,
                sync,
                fade_frames,
                stinger,
                engine,
            )?;
        }
        Ok(())
    }
}

impl SnapshotDef {
    /// Sets the mixer to this. Without `seconds` it takes as long as the snapshot says.
    pub fn apply(&self, seconds: Option<f32>, engine: &mut AudioEngine) -> Result<(), AudioError> {
        let seconds = seconds.unwrap_or(self.default_fade_secs).max(0.0);
        let fade = Some((seconds * engine.sample_rate() as f32).round() as u32);
        for (name, to) in &self.buses {
            let Some(bus) = engine.bus_id_by_name(name) else {
                continue;
            };
            if let Some(volume) = to.volume {
                engine.set_bus_volume(bus, volume, fade)?;
            }
            if let Some(mute) = to.mute {
                engine.set_bus_mute(bus, mute, fade)?;
            }
            if let Some(low_pass) = to.low_pass_hz {
                engine.set_bus_low_pass(bus, low_pass)?;
            }
            if let Some(send) = to.reverb_send {
                engine.set_bus_reverb_send(bus, send)?;
            }
        }
        Ok(())
    }
}
