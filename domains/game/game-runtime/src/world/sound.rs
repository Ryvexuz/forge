//! Which sounds, events, music and mixer changes a level asks for, as plain commands for
//! whatever plays them.

use std::collections::BTreeMap;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{EntityId, MusicRequest, SoundRequest, StingerRequest};
use live_link::level_document::Sound;

/// Distance in metres at which a sound that a script or a cutscene starts at a place falls silent.
pub const SCRIPT_RANGE: f32 = 30.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Voice {
    /// Sound asset name or event name inside a sound bank.
    pub sound: String,
    /// `None` plays it everywhere at the same volume.
    pub at: Option<Vec3>,
    /// Where the front of its entity points, for events that are louder on one side.
    pub facing: Vec3,
    /// Entity this sound is attached to (used for occlusion ignore & tracking).
    pub entity: Option<EntityId>,
    /// Distance in metres at which it falls silent, for sounds with a place.
    pub range: f32,
    pub volume: f32,
    pub pitch: f32,
    pub looping: bool,
    /// How many seconds into the sound it begins.
    pub start: f64,
    /// Initial per-instance numeric parameter overrides.
    pub params: Vec<(String, f32)>,
    /// Initial per-instance switch state overrides.
    pub states: Vec<(String, String)>,
    /// Deterministic seed for random containers/ranges (never from wall clock).
    pub seed: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SoundCommand {
    Start(u64, Voice),
    /// The new place, and where the front of the entity points.
    Move(u64, Vec3, Vec3),
    /// How fast and high it is from now on, next to how it was recorded.
    Pitch(u64, f32),
    Stop(u64),
    StopFade(u64, f32),
    SetParam {
        name: String,
        value: f32,
        handle: Option<u64>,
    },
    SetState {
        name: String,
        value: String,
        handle: Option<u64>,
    },
    Music(MusicRequest),
    StopMusic(Option<f32>),
    Stinger(StingerRequest),
    BusVolume {
        bus: String,
        volume: f32,
        fade: Option<f32>,
    },
    Snapshot {
        name: String,
        fade: Option<f32>,
    },
    /// A new level begins.
    StopAll,
}

/// A place and where the front points.
type Spot = (Vec3, Vec3);

/// Where an entity is and where its front points.
pub fn spot(of: &Transform) -> Spot {
    (of.translation, of.rotation.rotate_vec(-Vec3::Z))
}

#[derive(Debug)]
pub struct Sounds {
    /// Handles never come back, not even in the next level.
    last: u64,
    /// Deterministic base seed inherited from the game's seed.
    seed: u64,
    /// Sounds attached to an entity (component `sound` or `audio.post(..., { on = entity })`).
    attached: BTreeMap<u64, (EntityId, Option<Spot>)>,
    commands: Vec<SoundCommand>,
}

impl Default for Sounds {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Sounds {
    pub fn new(seed: u64) -> Self {
        Self {
            last: 0,
            seed,
            attached: BTreeMap::new(),
            commands: Vec::new(),
        }
    }

    pub fn restart(&mut self) {
        self.attached.clear();
        // Nobody heard what was asked for since the last frame.
        self.commands.clear();
        self.commands.push(SoundCommand::StopAll);
    }

    /// Forgets what was to be heard, where nobody listens.
    pub fn silence(&mut self) {
        self.commands.clear();
    }

    fn mix_seed(&self, handle: u64) -> u64 {
        let mut x = self.seed ^ handle.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    /// Resolves the deterministic seed that will be used for the next started sound.
    pub fn next_seed(&self, requested: u64) -> u64 {
        if requested != 0 {
            requested
        } else {
            self.mix_seed(self.last + 1)
        }
    }

    fn start(&mut self, mut voice: Voice) -> u64 {
        self.last += 1;
        if voice.seed == 0 {
            voice.seed = self.mix_seed(self.last);
        }
        self.commands.push(SoundCommand::Start(self.last, voice));
        self.last
    }

    pub fn play(&mut self, request: SoundRequest, of: Option<&Transform>) -> u64 {
        let of = of.filter(|_| request.on.is_some()).map(spot);
        let spot = of.or(request.at.map(|at| (at, -Vec3::Z)));
        let entity = request.on;
        let handle = self.start(Voice {
            sound: request.sound,
            at: spot.map(|(at, _)| at),
            facing: spot.map_or(-Vec3::Z, |(_, facing)| facing),
            entity,
            range: SCRIPT_RANGE,
            volume: request.volume,
            pitch: request.pitch,
            looping: request.looping,
            start: request.start,
            params: request.params,
            states: request.states,
            seed: request.seed,
        });
        if let Some(entity) = entity {
            self.attached.insert(handle, (entity, spot));
        }
        handle
    }

    /// Starts the sound component of an entity.
    pub fn carry(&mut self, entity: EntityId, sound: &Sound, of: &Transform) {
        let (at, facing) = spot(of);
        let at = (sound.range > 0.0).then_some(at);
        let name = sound.event.clone().unwrap_or_else(|| sound.asset.clone());
        let handle = self.start(Voice {
            sound: name,
            at,
            facing,
            entity: Some(entity),
            range: sound.range,
            volume: sound.volume,
            pitch: sound.pitch,
            looping: sound.looping,
            start: 0.0,
            params: Vec::new(),
            states: Vec::new(),
            seed: 0,
        });
        let spot = at.map(|at| (at, facing));
        self.attached.insert(handle, (entity, spot));
    }

    /// Plays a sound faster and higher, or slower and lower.
    pub fn pace(&mut self, handle: u64, pitch: f32) {
        self.commands.push(SoundCommand::Pitch(handle, pitch));
    }

    pub fn stop(&mut self, handle: u64, fade: Option<f32>) {
        self.attached.remove(&handle);
        match fade {
            Some(secs) => self.commands.push(SoundCommand::StopFade(handle, secs)),
            None => self.commands.push(SoundCommand::Stop(handle)),
        }
    }

    pub fn set_param(&mut self, name: String, value: f32, handle: Option<u64>) {
        self.commands.push(SoundCommand::SetParam {
            name,
            value,
            handle,
        });
    }

    pub fn set_state(&mut self, name: String, value: String, handle: Option<u64>) {
        self.commands.push(SoundCommand::SetState {
            name,
            value,
            handle,
        });
    }

    pub fn music(&mut self, request: MusicRequest) {
        self.commands.push(SoundCommand::Music(request));
    }

    pub fn stop_music(&mut self, fade: Option<f32>) {
        self.commands.push(SoundCommand::StopMusic(fade));
    }

    pub fn stinger(&mut self, request: StingerRequest) {
        self.commands.push(SoundCommand::Stinger(request));
    }

    pub fn bus_volume(&mut self, bus: String, volume: f32, fade: Option<f32>) {
        self.commands
            .push(SoundCommand::BusVolume { bus, volume, fade });
    }

    pub fn snapshot(&mut self, name: String, fade: Option<f32>) {
        self.commands.push(SoundCommand::Snapshot { name, fade });
    }

    pub fn entity_gone(&mut self, entity: EntityId) {
        let doomed: Vec<u64> = self
            .attached
            .iter()
            .filter_map(|(&handle, &(owner, _))| (owner == entity).then_some(handle))
            .collect();
        for handle in doomed {
            self.stop(handle, None);
        }
    }

    /// Moves attached sounds to where their entities are and hands out everything since last time.
    pub fn take(&mut self, place: impl Fn(EntityId) -> Option<Transform>) -> Vec<SoundCommand> {
        for (&handle, (entity, known)) in &mut self.attached {
            if let (Some(old), Some(new)) = (*known, place(*entity).as_ref().map(spot))
                && old != new
            {
                *known = Some(new);
                self.commands.push(SoundCommand::Move(handle, new.0, new.1));
            }
        }
        std::mem::take(&mut self.commands)
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;

    use super::*;

    #[test]
    fn a_carried_sound_follows_its_entity_and_ends_with_it() {
        let mut sounds = Sounds::default();
        let hum = Sound {
            asset: "hum".into(),
            event: None,
            volume: 0.5,
            pitch: 1.0,
            range: 8.0,
            looping: true,
            autoplay: true,
        };
        let here = Transform::IDENTITY;
        let there = Transform::new(Vec3::X, Quat::IDENTITY, Vec3::ONE);
        let right = Quat::from_axis_angle(Vec3::Y, -std::f32::consts::FRAC_PI_2);
        let turned = Transform::new(Vec3::X, right, Vec3::ONE);
        sounds.carry(7, &hum, &here);
        let commands = sounds.take(|_| Some(here));
        let [SoundCommand::Start(handle, voice)] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        assert_eq!((voice.range, voice.at), (8.0, Some(Vec3::ZERO)));
        assert_eq!(
            sounds.take(|_| Some(there)),
            [SoundCommand::Move(*handle, Vec3::X, -Vec3::Z)]
        );
        assert_eq!(sounds.take(|_| Some(there)), []);
        let commands = sounds.take(|_| Some(turned));
        let [SoundCommand::Move(_, Vec3::X, facing)] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        assert!((*facing - Vec3::X).length() < 1e-6, "{facing:?}");
        sounds.entity_gone(7);
        assert_eq!(sounds.take(|_| None), [SoundCommand::Stop(*handle)]);

        let everywhere = Sound { range: 0.0, ..hum };
        sounds.carry(8, &everywhere, &here);
        assert_eq!(sounds.take(|_| Some(there)).len(), 1);
        sounds.restart();
        assert_eq!(sounds.take(|_| Some(here)), [SoundCommand::StopAll]);
    }
}
