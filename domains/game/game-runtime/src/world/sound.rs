//! Which sounds a level starts, stops and moves, as plain commands for whatever plays them.

use std::collections::BTreeMap;

use foundation::vec::Vec3;
use game_script::{EntityId, SoundRequest};
use live_link::level_document::Sound;

/// Distance in metres at which a sound that a script starts at a place falls silent.
const SCRIPT_RANGE: f32 = 30.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Voice {
    /// Asset name.
    pub sound: String,
    /// `None` plays it everywhere at the same volume.
    pub at: Option<Vec3>,
    /// Distance in metres at which it falls silent, for sounds with a place.
    pub range: f32,
    pub volume: f32,
    pub pitch: f32,
    pub looping: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SoundCommand {
    Start(u64, Voice),
    Move(u64, Vec3),
    Stop(u64),
    /// A new level begins.
    StopAll,
}

#[derive(Debug, Default)]
pub struct Sounds {
    /// Handles never come back, not even in the next level.
    last: u64,
    /// Sounds that belong to an entity, go where it goes and end with it.
    carried: BTreeMap<EntityId, (u64, Option<Vec3>)>,
    commands: Vec<SoundCommand>,
}

impl Sounds {
    pub fn restart(&mut self) {
        self.carried.clear();
        // Nobody heard what was asked for since the last frame.
        self.commands.clear();
        self.commands.push(SoundCommand::StopAll);
    }

    /// Forgets what was to be heard, where nobody listens.
    pub fn silence(&mut self) {
        self.commands.clear();
    }

    fn start(&mut self, voice: Voice) -> u64 {
        self.last += 1;
        self.commands.push(SoundCommand::Start(self.last, voice));
        self.last
    }

    pub fn play(&mut self, request: SoundRequest) -> u64 {
        self.start(Voice {
            sound: request.sound,
            at: request.at,
            range: SCRIPT_RANGE,
            volume: request.volume,
            pitch: request.pitch,
            looping: request.looping,
        })
    }

    /// Starts the sound component of an entity.
    pub fn carry(&mut self, entity: EntityId, sound: &Sound, at: Vec3) {
        let at = (sound.range > 0.0).then_some(at);
        let handle = self.start(Voice {
            sound: sound.asset.clone(),
            at,
            range: sound.range,
            volume: sound.volume,
            pitch: sound.pitch,
            looping: sound.looping,
        });
        self.carried.insert(entity, (handle, at));
    }

    pub fn stop(&mut self, handle: u64) {
        self.commands.push(SoundCommand::Stop(handle));
    }

    pub fn entity_gone(&mut self, entity: EntityId) {
        if let Some((handle, _)) = self.carried.remove(&entity) {
            self.stop(handle);
        }
    }

    /// Moves carried sounds to where their entities are and hands out everything since last time.
    pub fn take(&mut self, place: impl Fn(EntityId) -> Option<Vec3>) -> Vec<SoundCommand> {
        for (entity, (handle, at)) in &mut self.carried {
            if let (Some(old), Some(new)) = (*at, place(*entity))
                && old != new
            {
                *at = Some(new);
                self.commands.push(SoundCommand::Move(*handle, new));
            }
        }
        std::mem::take(&mut self.commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_carried_sound_follows_its_entity_and_ends_with_it() {
        let mut sounds = Sounds::default();
        let hum = Sound {
            asset: "hum".into(),
            volume: 0.5,
            pitch: 1.0,
            range: 8.0,
            looping: true,
            autoplay: true,
        };
        sounds.carry(7, &hum, Vec3::ZERO);
        let commands = sounds.take(|_| Some(Vec3::ZERO));
        let [SoundCommand::Start(handle, voice)] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        assert_eq!((voice.range, voice.at), (8.0, Some(Vec3::ZERO)));
        assert_eq!(
            sounds.take(|_| Some(Vec3::X)),
            [SoundCommand::Move(*handle, Vec3::X)]
        );
        assert_eq!(sounds.take(|_| Some(Vec3::X)), []);
        sounds.entity_gone(7);
        assert_eq!(sounds.take(|_| None), [SoundCommand::Stop(*handle)]);

        let everywhere = Sound { range: 0.0, ..hum };
        sounds.carry(8, &everywhere, Vec3::ZERO);
        assert_eq!(sounds.take(|_| Some(Vec3::X)).len(), 1);
        sounds.restart();
        assert_eq!(sounds.take(|_| Some(Vec3::ZERO)), [SoundCommand::StopAll]);
    }
}
