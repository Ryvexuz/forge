//! Lets the sounds of a cutscene be heard while it plays in the editor.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use game_audio::{
    AudioEngine, AudioEvent, BusId, DistanceModel, EngineConfig, EventInstanceId, EventPlayOptions,
    EventSystem, Listener, PlayParams, SoundData, Source3D, VoiceId,
};
use game_runtime::world::{SCRIPT_RANGE, SoundBank};
use sequence::{Sequence, SoundDef, SoundNow};
use sound_screen::{Library, Sounds};
use studio_ui::Context;
use studio_ui::loading;

use crate::paths;
use crate::stage::Stage;

/// Seconds in which sounds end that somebody stops.
const HUSH: f32 = 0.02;
/// So far a sound may be from where it should be before it is put right.
const OFF: f64 = 0.12;
/// Later than this, a sound that begins in the middle fades in, so that it does not click.
const LATE: f64 = 0.25;
/// How much of a sound is heard at once while somebody drags the playhead, in seconds.
const GRAIN: f64 = 0.1;
/// So that chance is not the same as in other parts of the editor.
const SEED: u64 = 0x53_43_45_4e;

/// Opens an engine, when the first sound plays.
pub type Open = Box<dyn FnMut() -> Result<AudioEngine, String>>;

/// Opens the computer's output beside everything else, because that can take more than a second.
fn live(ctx: &Context) -> Receiver<Result<AudioEngine, String>> {
    let (done, wait) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let engine = AudioEngine::new_live(EngineConfig::default()).map_err(|e| e.to_string());
        // Nobody waits any more if the cutscene was closed.
        let _ = done.send(engine);
        ctx.request_repaint();
    });
    wait
}

fn read_bank(root: &Path, path: &str) -> Result<SoundBank, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
    SoundBank::read(&text)
}

enum Voice {
    Plain(VoiceId),
    /// An event of a bank.
    Event(String, EventInstanceId),
    /// It is over, or could not be played.
    Silent,
}

/// What of a cutscene is heard now.
pub struct Heard {
    /// Another engine than that of the computer's output.
    open: Option<Open>,
    /// The computer's output, while it is being opened.
    opening: Option<Receiver<Result<AudioEngine, String>>>,
    engine: Option<AudioEngine>,
    banks: loading::Library<SoundBank>,
    systems: BTreeMap<String, (Arc<SoundBank>, EventSystem)>,
    /// Each with when its first moment was, by the clock of the engine.
    voices: BTreeMap<Vec<usize>, (Voice, f64)>,
    /// The sequence that the voices are of.
    of: Option<Arc<Sequence>>,
    pub muted: bool,
    /// Where the playhead was when it was last heard while it stood still, and until when that
    /// is heard by the clock of the engine.
    scrubbed: Option<(f64, f64)>,
    /// Why nothing is heard.
    pub problem: Option<String>,
}

/// What it needs to know in each frame.
pub struct Now<'a> {
    pub ctx: &'a Context,
    pub sequence: &'a Arc<Sequence>,
    pub time: f64,
    /// 0 while it stands still.
    pub speed: f64,
    /// Somebody is dragging the playhead.
    pub scrubs: bool,
    pub library: &'a mut Library,
    pub sounds: Sounds<'a>,
    /// Knows who hears it and where sounds come from.
    pub stage: &'a mut dyn Stage,
}

impl Now<'_> {
    /// Where a sound comes from. `None` for one that is everywhere.
    fn place_of(&mut self, sound: &SoundDef) -> Option<[f32; 3]> {
        self.stage.ear()?;
        self.stage.sounds_at(sound.from.as_deref()?)
    }
}

/// As the game places the sounds of a cutscene.
fn source(at: [f32; 3]) -> Source3D {
    Source3D {
        position: at,
        distance_model: DistanceModel::Linear {
            ref_distance: 1.0,
            max_distance: SCRIPT_RANGE,
        },
        ..Source3D::default()
    }
}

impl Heard {
    pub fn new(root: &Path) -> Self {
        Self {
            open: None,
            opening: None,
            engine: None,
            banks: loading::Library::new(root, read_bank),
            systems: BTreeMap::new(),
            voices: BTreeMap::new(),
            of: None,
            muted: false,
            scrubbed: None,
            problem: None,
        }
    }

    pub fn play_through(&mut self, open: Open) {
        self.open = Some(open);
        self.opening = None;
        self.engine = None;
        self.systems.clear();
        self.voices.clear();
    }

    pub fn engine(&mut self) -> Option<&mut AudioEngine> {
        self.engine.as_mut()
    }

    /// How many sounds are heard.
    pub fn count(&self) -> usize {
        let voices = self.voices.values();
        voices
            .filter(|(voice, _)| !matches!(voice, Voice::Silent))
            .count()
    }

    /// Files may have changed.
    pub fn refresh(&mut self) {
        self.banks.refresh();
    }

    pub fn stop(&mut self) {
        for (voice, _) in std::mem::take(&mut self.voices).into_values() {
            self.end(voice, HUSH);
        }
        self.of = None;
    }

    fn end(&mut self, voice: Voice, fade: f32) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        let fade = Some((fade * engine.sample_rate() as f32) as u32);
        // A voice that ended by itself needs no more.
        let _ = match voice {
            Voice::Plain(id) => engine.stop_voice(id, fade),
            Voice::Event(bank, id) => match self.systems.get_mut(&bank) {
                Some((_, system)) => system.stop_instance(id, fade, engine),
                None => Ok(()),
            },
            Voice::Silent => Ok(()),
        };
    }

    /// Follows the playhead.
    pub fn update(&mut self, mut now: Now<'_>) {
        self.banks.update();
        self.collect();
        if now.speed <= 0.0 || self.muted {
            self.stop();
            if now.scrubs && !self.muted {
                self.scrub(&mut now);
            } else {
                self.scrubbed = None;
            }
            return;
        }
        self.scrubbed = None;
        self.listen(&mut now);
        if !self
            .of
            .as_ref()
            .is_some_and(|of| Arc::ptr_eq(of, now.sequence))
        {
            // Somebody changes it while it plays: the sounds are put right below.
            self.of = Some(now.sequence.clone());
        }
        let sequence = now.sequence.clone();
        let due = sequence.heard_at(now.time);
        let keys: BTreeSet<&Vec<usize>> = due.iter().map(|sound| &sound.which).collect();
        let gone: Vec<Vec<usize>> = (self.voices.keys())
            .filter(|key| !keys.contains(key))
            .cloned()
            .collect();
        for key in gone {
            let fade = fade_of(&sequence, &key);
            if let Some((voice, _)) = self.voices.remove(&key) {
                self.end(voice, fade);
            }
        }
        for sound in due {
            if let Err(problem) = self.follow(&mut now, sound) {
                self.problem = Some(problem);
            }
        }
    }

    /// Whoever hears it goes along with the view.
    fn listen(&mut self, now: &mut Now<'_>) {
        if let (Some(engine), Some(ear)) = (&mut self.engine, now.stage.ear()) {
            let listener = Listener {
                position: ear.at,
                forward: ear.forward,
                up: ear.up,
                ..Listener::default()
            };
            if let Err(problem) = engine.set_listener(listener) {
                self.problem = Some(problem.to_string());
            }
        }
    }

    /// Takes a sound along with the role that it comes from.
    fn carry(&mut self, which: &[usize], at: [f32; 3]) -> Result<(), String> {
        let (Some(engine), Some((voice, _))) = (&mut self.engine, self.voices.get(which)) else {
            return Ok(());
        };
        let done = match voice {
            Voice::Plain(id) => engine.set_voice_spatial(*id, source(at)),
            Voice::Event(bank, id) => match self.systems.get_mut(bank) {
                Some((_, system)) => system.set_instance_place(*id, at, [0.0, 0.0, -1.0], engine),
                None => Ok(()),
            },
            Voice::Silent => Ok(()),
        };
        done.map_err(|e| e.to_string())
    }

    /// Lets a moment of what is at the playhead be heard, so that somebody who drags it finds a
    /// word or a beat.
    fn scrub(&mut self, now: &mut Now<'_>) {
        let clock = self.engine.as_ref().map_or(0.0, seconds);
        if self
            .scrubbed
            .is_some_and(|(at, until)| at == now.time || clock < until)
        {
            return;
        }
        self.scrubbed = Some((now.time, clock + GRAIN));
        self.listen(now);
        let sequence = now.sequence.clone();
        for sound in sequence.heard_at(now.time) {
            if let Err(problem) = self.grain(now, sound) {
                self.problem = Some(problem);
            }
        }
    }

    fn grain(&mut self, now: &mut Now<'_>, sound: SoundNow<'_>) -> Result<(), String> {
        let gone = now.time - sound.began;
        let Some(voice) = self.begin(now, sound.sound, gone, 1.0)? else {
            return Ok(());
        };
        let ids = match voice {
            Voice::Plain(id) => vec![id],
            Voice::Event(bank, id) => match self.systems.get(&bank) {
                Some((_, system)) => system.instance_voices(id),
                None => Vec::new(),
            },
            Voice::Silent => Vec::new(),
        };
        let Some(engine) = &mut self.engine else {
            return Ok(());
        };
        let frames = |seconds: f64| (seconds * f64::from(engine.sample_rate())) as u32;
        let (end, fade) = (
            engine.frame() + u64::from(frames(GRAIN)),
            frames(HUSH.into()),
        );
        for id in ids {
            let done = engine.stop_voice_at(id, end, Some(fade));
            done.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Begins a sound, or puts it right if it is elsewhere than the playhead.
    fn follow(&mut self, now: &mut Now<'_>, sound: SoundNow<'_>) -> Result<(), String> {
        let gone = now.time - sound.began;
        if let Some((_, began)) = self.voices.get(&sound.which) {
            let clock = self.engine.as_ref().map_or(0.0, seconds);
            // The playhead may have gone back, or somebody changed when it begins.
            if ((clock - began) * now.speed - gone).abs() <= OFF {
                return match now.place_of(sound.sound) {
                    Some(at) => self.carry(&sound.which, at),
                    None => Ok(()),
                };
            }
            if let Some((voice, _)) = self.voices.remove(&sound.which) {
                self.end(voice, HUSH);
            }
        }
        let Some(voice) = self.begin(now, sound.sound, gone, now.speed)? else {
            return Ok(());
        };
        let clock = self.engine.as_ref().map_or(0.0, seconds);
        let began = clock - gone / now.speed;
        self.voices.insert(sound.which, (voice, began));
        Ok(())
    }

    /// Plays a sound that began `gone` seconds ago. `None` while its file is being read or the
    /// output is being opened.
    fn begin(
        &mut self,
        now: &mut Now<'_>,
        def: &SoundDef,
        gone: f64,
        speed: f64,
    ) -> Result<Option<Voice>, String> {
        let at = now.place_of(def);
        if self.engine.is_none() {
            if self.running(now.ctx)?.is_none() {
                return Ok(None);
            }
            self.listen(now);
        }
        let from = f64::from(def.start) + gone;
        if let Some(event) = &def.event {
            let id = self.event(now, (def, event), at, (from, speed))?;
            return Ok(id.map(|id| Voice::Event(def.sound.clone(), id)));
        }
        let Some(clip) = self.clip(now, &def.sound)? else {
            return Ok(None);
        };
        if from >= clip.duration_secs() {
            return Ok(Some(Voice::Silent));
        }
        let Some(engine) = &mut self.engine else {
            return Ok(None);
        };
        let id = engine.alloc_voice_id();
        let mut params = PlayParams::new(id);
        params.bus = BusId::Effects;
        params.gain = def.volume;
        params.spatial = at.map(source);
        // Faster is higher, as on a tape.
        params.pitch = speed as f32;
        params.start_offset_frames = clip.frame_at(from, None);
        params.fade_in_frames = if gone > LATE { 240 } else { 0 };
        let done = engine.play_memory_with_params(clip, params);
        done.map_err(|e| e.to_string())?;
        Ok(Some(Voice::Plain(id)))
    }

    /// The engine, which is opened if there is none. `None` while that takes its time.
    fn running(&mut self, ctx: &Context) -> Result<Option<&mut AudioEngine>, String> {
        if self.engine.is_none() {
            let opened = match &mut self.open {
                Some(open) => open(),
                None => {
                    let opening = self.opening.get_or_insert_with(|| live(ctx));
                    let opened = match opening.try_recv() {
                        Ok(opened) => opened,
                        Err(TryRecvError::Empty) => return Ok(None),
                        Err(TryRecvError::Disconnected) => Err("it did not open".to_owned()),
                    };
                    self.opening = None;
                    opened
                }
            };
            match opened {
                Ok(engine) => self.engine = Some(engine),
                Err(problem) => {
                    // Once is enough to be told.
                    self.muted = true;
                    return Err(format!("There is no sound: {problem}"));
                }
            }
        }
        Ok(self.engine.as_mut())
    }

    fn clip(&self, now: &mut Now<'_>, path: &str) -> Result<Option<Arc<SoundData>>, String> {
        match now.library.get(now.ctx, path) {
            None => Ok(None),
            Some(Ok(sound)) => Ok(Some(sound.data)),
            Some(Err(error)) => Err(format!("`{path}` cannot be played: {error}")),
        }
    }

    /// Plays an event of a bank. `None` while its sounds are being read.
    fn event(
        &mut self,
        now: &mut Now<'_>,
        (def, event): (&SoundDef, &str),
        at: Option<[f32; 3]>,
        (from, speed): (f64, f64),
    ) -> Result<Option<EventInstanceId>, String> {
        let (path, volume) = (def.sound.as_str(), def.volume);
        let bank = match self.banks.get(now.ctx, path) {
            None => return Ok(None),
            Some(bank) => bank.map_err(|error| format!("`{path}`: {error}"))?,
        };
        let def = bank.event(event);
        let def = def.ok_or_else(|| format!("`{path}` has no event `{event}`"))?;
        let folder = paths::folder(path);
        let mut clips = Vec::new();
        for written in def.required_paths() {
            let file = now.sounds.place(folder, &written);
            match self.clip(now, &file)? {
                Some(clip) => clips.push((written, clip)),
                None => return Ok(None),
            }
        }
        let Some(engine) = &mut self.engine else {
            return Ok(None);
        };
        let shown = |e: game_audio::AudioError| e.to_string();
        let fresh = self
            .systems
            .get(path)
            .is_some_and(|(of, _)| Arc::ptr_eq(of, &bank));
        if !fresh {
            let system = EventSystem::new(bank.events.clone(), SEED, engine).map_err(shown)?;
            self.systems.insert(path.to_owned(), (bank.clone(), system));
        }
        let Some((_, system)) = self.systems.get_mut(path) else {
            return Ok(None);
        };
        for (written, clip) in clips {
            system.register_memory(written, clip);
        }
        let options = EventPlayOptions {
            volume_scale: volume,
            range_override: Some(SCRIPT_RANGE),
            start: from,
            pitch_scale: speed as f32,
            ..EventPlayOptions::default()
        };
        let start = engine.frame();
        let id = system.play_with_options(event, start, at, &options, engine);
        id.map(Some).map_err(shown)
    }

    /// Notices what has ended.
    fn collect(&mut self) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        for event in engine.poll_events() {
            if let AudioEvent::VoiceFinished { voice_id, .. }
            | AudioEvent::VoiceStolen { voice_id, .. }
            | AudioEvent::VoiceRejected { voice_id, .. } = event
            {
                for (_, system) in self.systems.values_mut() {
                    system.remove_finished_voice(voice_id);
                }
                for (voice, _) in self.voices.values_mut() {
                    if matches!(voice, Voice::Plain(id) if *id == voice_id) {
                        *voice = Voice::Silent;
                    }
                }
            }
        }
        engine.reclaim_retired();
    }
}

/// The clock of the engine, in seconds.
fn seconds(engine: &AudioEngine) -> f64 {
    engine.frame() as f64 / f64::from(engine.sample_rate())
}

/// In how many seconds a sound fades that has come to its end.
fn fade_of(sequence: &Sequence, which: &[usize]) -> f32 {
    match which {
        [sound] => sequence
            .def()
            .sounds
            .get(*sound)
            .map_or(HUSH, |sound| sound.fade),
        _ => HUSH,
    }
}
