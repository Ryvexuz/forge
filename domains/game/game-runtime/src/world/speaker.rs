//! Plays a level's [`SoundCommand`]s with `game-audio`.

use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_audio::{
    AudioEngine, AudioLimits, BusId, DistanceModel, EngineConfig, Listener, LoopRegion, PlayParams,
    SoundData, Source3D, VoiceId,
};

use super::crew::Task;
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
/// A sound that has to be read first and is later than this is left out, unless it goes on and on.
const LATE: Duration = Duration::from_millis(500);
/// How long a sound that was read stays without being played.
const IDLE: Duration = Duration::from_secs(60);

/// A sound of a level that is loaded in parts.
enum Clip {
    Loading(Task<Result<Arc<SoundData>, String>>),
    /// With when it was last played.
    Ready(Arc<SoundData>, Instant),
    Failed,
}

pub struct Speaker {
    engine: AudioEngine,
    level: Option<Rc<LoadedLevel>>,
    clips: BTreeMap<String, Clip>,
    /// What to play as soon as it has been read.
    waiting: BTreeMap<u64, (Voice, Instant)>,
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
            waiting: BTreeMap::new(),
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
            failed(self.carry_out(game, command));
        }
        for error in self.collect() {
            problems.push(error);
        }
        // Frees what has ended.
        for event in self.engine.poll_events() {
            if let game_audio::AudioEvent::VoiceFinished { voice_id, .. } = event {
                self.placed.remove(&voice_id.0);
            }
        }
        problems
    }

    /// Decodes the sounds of the level, unless it is loaded in parts.
    fn read(&mut self, game: &Game) -> Vec<String> {
        self.clips.clear();
        self.waiting.clear();
        let level = &game.world().level;
        let mut problems = Vec::new();
        for (name, bytes) in &level.sounds {
            let path = game.project().root.join(&level.document.assets[name].path);
            let clip = match decode(bytes, &path) {
                Ok(clip) => Clip::Ready(clip, Instant::now()),
                Err(error) => {
                    problems.push(unplayable(name, &error));
                    Clip::Failed
                }
            };
            self.clips.insert(name.clone(), clip);
        }
        problems
    }

    /// Reads a sound beside the game.
    fn fetch(&mut self, game: &Game, name: &str) {
        let world = game.world();
        let (files, document) = (world.files.clone(), world.level.document.clone());
        let Some(asset) = document.assets.get(name) else {
            return;
        };
        let path = game.project().root.join(&asset.path);
        let wanted = name.to_owned();
        let task = world.crew.run(move || {
            let bytes = files.bytes(&document, &wanted)?;
            decode(&bytes, &path)
        });
        self.clips.insert(name.to_owned(), Clip::Loading(task));
    }

    /// Takes in what was read, plays what waited for it and frees what nobody hears.
    fn collect(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, clip) in &mut self.clips {
            if let Clip::Loading(task) = clip
                && let Some(result) = task.poll()
            {
                *clip = match result.and_then(|result| result) {
                    Ok(data) => Clip::Ready(data, Instant::now()),
                    Err(error) => {
                        problems.push(unplayable(name, &error));
                        Clip::Failed
                    }
                };
            }
        }
        if !self.waiting.is_empty() {
            for (handle, (voice, since)) in std::mem::take(&mut self.waiting) {
                match self.clips.get(&voice.sound) {
                    Some(Clip::Loading(_)) => {
                        self.waiting.insert(handle, (voice, since));
                    }
                    Some(Clip::Ready(clip, _)) if voice.looping || since.elapsed() < LATE => {
                        let clip = clip.clone();
                        if let Err(error) = self.start(handle, &voice, clip) {
                            problems.push(error.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        let parts = |level: &Rc<LoadedLevel>| level.document.world.parts.is_some();
        if self.level.as_ref().is_some_and(parts) {
            // What still plays keeps its sound.
            self.clips.retain(|_, clip| match clip {
                Clip::Ready(_, used) => used.elapsed() < IDLE,
                _ => true,
            });
        }
        problems
    }

    fn carry_out(
        &mut self,
        game: &Game,
        command: SoundCommand,
    ) -> Result<(), game_audio::AudioError> {
        match command {
            SoundCommand::Start(handle, voice) => {
                if !self.clips.contains_key(&voice.sound) {
                    self.fetch(game, &voice.sound);
                }
                match self.clips.get_mut(&voice.sound) {
                    Some(Clip::Ready(clip, used)) => {
                        *used = Instant::now();
                        let clip = clip.clone();
                        self.start(handle, &voice, clip)
                    }
                    Some(Clip::Loading(_)) => {
                        self.waiting.insert(handle, (voice, Instant::now()));
                        Ok(())
                    }
                    // Reported when it was read.
                    Some(Clip::Failed) | None => Ok(()),
                }
            }
            SoundCommand::Move(handle, to) if self.waiting.contains_key(&handle) => {
                if let Some((voice, _)) = self.waiting.get_mut(&handle) {
                    voice.at = voice.at.map(|_| to);
                }
                Ok(())
            }
            SoundCommand::Move(handle, to) => match self.placed.get_mut(&handle) {
                Some(source) => {
                    source.position = to.to_array();
                    self.engine.set_voice_spatial(VoiceId(handle), *source)
                }
                None => Ok(()),
            },
            SoundCommand::Stop(handle) if self.waiting.remove(&handle).is_some() => Ok(()),
            SoundCommand::Stop(handle) => {
                self.placed.remove(&handle);
                self.engine.stop_voice(VoiceId(handle), Some(FADE))
            }
            SoundCommand::StopAll => {
                self.waiting.clear();
                self.placed.clear();
                self.engine.stop_all(Some(FADE))
            }
        }
    }

    fn start(
        &mut self,
        handle: u64,
        voice: &Voice,
        clip: Arc<SoundData>,
    ) -> Result<(), game_audio::AudioError> {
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
        self.engine.play_memory_with_params(clip, params)?;
        Ok(())
    }
}

fn decode(bytes: &[u8], path: &Path) -> Result<Arc<SoundData>, String> {
    let limits = AudioLimits::for_memory();
    let clip = if bytes.starts_with(b"RIFF") {
        AudioEngine::load_wav_bytes(bytes, &limits)
    } else {
        // The other decoders read files only.
        AudioEngine::load_file(path, &limits)
    };
    clip.map_err(|e| e.to_string())
}

fn unplayable(name: &str, error: &str) -> String {
    format!("sound `{name}` cannot be played: {error}")
}
