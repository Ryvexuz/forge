//! Plays a level's [`SoundCommand`]s with `game-audio`.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use foundation::vec::Vec3;
use game_audio::{
    AudioEngine, AudioLimits, BusId, DistanceModel, EngineConfig, Listener, LoopRegion, PlayParams,
    SoundData, Source3D, VoiceId,
};

use super::game::Game;
use super::picture::View;
use super::project::LoadedLevel;
use super::sound::{SoundCommand, Voice};

/// Everything from levels and scripts goes here. The format has no buses yet.
const BUS: BusId = BusId::Effects;
/// Within this many metres a sound is as loud as it gets.
const NEAR: f32 = 1.0;
/// Frames in which a stopped sound fades, so that it does not click.
const FADE: u32 = 480;

pub struct Speaker {
    engine: AudioEngine,
    level: Option<Rc<LoadedLevel>>,
    clips: BTreeMap<String, Arc<SoundData>>,
    /// Sounds with a place, to move them.
    placed: BTreeMap<u64, Source3D>,
}

impl Speaker {
    /// Uses the computer's audio output.
    pub fn live() -> Result<Self, String> {
        let engine = AudioEngine::new_live(EngineConfig::default());
        Ok(Self::new(engine.map_err(|e| e.to_string())?))
    }

    /// Uses an engine that is set up already, such as an offline one.
    pub fn new(engine: AudioEngine) -> Self {
        Self {
            engine,
            level: None,
            clips: BTreeMap::new(),
            placed: BTreeMap::new(),
        }
    }

    pub fn engine_mut(&mut self) -> &mut AudioEngine {
        &mut self.engine
    }

    /// Carries out what the game asked for since the last frame, as heard from `view`. Returns what
    /// could not be played. The game goes on without it.
    pub fn play(&mut self, game: &mut Game, view: &View) -> Vec<String> {
        let mut problems = Vec::new();
        let commands = game.take_sounds();
        let level = &game.world().level;
        let known = self.level.as_ref();
        if known.is_none_or(|known| !Rc::ptr_eq(known, level)) {
            self.level = Some(level.clone());
            problems = self.read(game);
        }
        let listener = Listener {
            position: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
            ..Listener::default()
        };
        let mut failed = |result: Result<(), game_audio::AudioError>| {
            if let Err(error) = result {
                problems.push(error.to_string());
            }
        };
        failed(self.engine.set_listener(listener));
        for command in commands {
            failed(self.carry_out(command));
        }
        // Frees what has ended.
        for event in self.engine.poll_events() {
            if let game_audio::AudioEvent::VoiceFinished { voice_id, .. } = event {
                self.placed.remove(&voice_id.0);
            }
        }
        problems
    }

    /// Decodes the sounds of the level.
    fn read(&mut self, game: &Game) -> Vec<String> {
        self.clips.clear();
        let level = &game.world().level;
        let mut problems = Vec::new();
        for (name, bytes) in &level.sounds {
            let limits = AudioLimits::for_memory();
            let clip = if bytes.starts_with(b"RIFF") {
                AudioEngine::load_wav_bytes(bytes, &limits)
            } else {
                // The other decoders read files only.
                let path = &level.document.assets[name].path;
                AudioEngine::load_file(&game.project().root.join(path), &limits)
            };
            match clip {
                Ok(clip) => {
                    self.clips.insert(name.clone(), clip);
                }
                Err(error) => problems.push(format!("sound `{name}` cannot be played: {error}")),
            }
        }
        problems
    }

    fn carry_out(&mut self, command: SoundCommand) -> Result<(), game_audio::AudioError> {
        match command {
            SoundCommand::Start(handle, voice) => self.start(handle, &voice),
            SoundCommand::Move(handle, to) => match self.placed.get_mut(&handle) {
                Some(source) => {
                    source.position = to.to_array();
                    self.engine.set_voice_spatial(VoiceId(handle), *source)
                }
                None => Ok(()),
            },
            SoundCommand::Stop(handle) => {
                self.placed.remove(&handle);
                self.engine.stop_voice(VoiceId(handle), Some(FADE))
            }
            SoundCommand::StopAll => {
                self.placed.clear();
                self.engine.stop_all(Some(FADE))
            }
        }
    }

    fn start(&mut self, handle: u64, voice: &Voice) -> Result<(), game_audio::AudioError> {
        let Some(clip) = self.clips.get(&voice.sound) else {
            // Reported when the level was read.
            return Ok(());
        };
        let place = |at: Vec3| Source3D {
            position: at.to_array(),
            distance_model: DistanceModel::Linear {
                ref_distance: NEAR.min(voice.range / 2.0),
                max_distance: voice.range,
            },
            ..Source3D::default()
        };
        let mut params = PlayParams::new(VoiceId(handle));
        params.bus = BUS;
        params.gain = voice.volume;
        params.pitch = voice.pitch;
        params.spatial = voice.at.map(place);
        params.loop_region = voice
            .looping
            .then(|| LoopRegion::new(0, clip.frames() as u64))
            .flatten();
        if let Some(source) = params.spatial {
            self.placed.insert(handle, source);
        }
        self.engine.play_memory_with_params(clip.clone(), params)?;
        Ok(())
    }
}
