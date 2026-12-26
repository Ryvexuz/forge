//! Plays parts of the bank while they are made.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use game_audio::{
    AudioEngine, AudioError, AudioEvent, EngineConfig, EventInstanceId, EventPlayOptions,
    EventSystem, MusicSystem, SyncPoint,
};
use game_runtime::world::{BUSES, MusicBank, MusicStart, SnapshotDef, SoundBank};
use studio_ui::Context;

use crate::library::{Library, Sounds};

/// Frames in which a sound ends that someone stops.
const FADE: u32 = 480;
/// So that chance is not the same in every session.
const SEED: u64 = 0x50_4c_41_59;

/// What someone wants to hear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tune {
    Event(String),
    /// A segment, a playlist or a state.
    Music(String),
}

/// Opens an engine, when the first sound plays.
pub type Open = Box<dyn FnMut() -> Result<AudioEngine, String>>;

/// The engine and everything in it that follows the bank.
struct Playing {
    engine: AudioEngine,
    events: EventSystem,
    music: MusicSystem,
    /// The music that `music` was made from.
    pieces: MusicBank,
    /// Version of the sounds it was made with.
    sounds: u64,
    /// It has to start again to be heard as it is now.
    stale: bool,
}

pub struct Trial {
    /// Another engine than that of the computer's output.
    open: Option<Open>,
    /// The computer's output, while it is being opened.
    opening: Option<Receiver<Result<AudioEngine, String>>>,
    playing: Option<Playing>,
    /// Asked for, but its sounds are still being read.
    waiting: Option<Tune>,
    event: Option<(String, EventInstanceId)>,
    tune: Option<String>,
    /// Revision of the document that plays.
    revision: Option<u64>,
    /// Metres between the ear and the sound.
    pub distance: f32,
    /// How far the front of the sound points past the ear, as an angle in radians.
    pub turned: f32,
    values: BTreeMap<String, f32>,
    states: BTreeMap<String, String>,
    snapshot: Option<(String, SnapshotDef)>,
    /// How loud it is, for the meter.
    pub loudness: f32,
    pub problem: Option<String>,
}

/// Opens the computer's output beside everything else, because that can take more than a second.
fn live(ctx: &Context) -> Receiver<Result<AudioEngine, String>> {
    let (done, wait) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut config = EngineConfig::default();
        config.mixer.reverb.wet_level = 0.35;
        // Nobody waits any more if the editor was closed.
        let _ = done.send(AudioEngine::new_live(config).map_err(|e| e.to_string()));
        ctx.request_repaint();
    });
    wait
}

/// The path of a sound, and the sound once it is read.
struct Shelf<'a> {
    ctx: &'a Context,
    library: &'a mut Library,
    sounds: Sounds<'a>,
    folder: &'a str,
    /// Something is not there yet.
    missing: bool,
    problem: Option<String>,
}

impl Shelf<'_> {
    fn take(
        &mut self,
        written: &str,
        music: Option<u32>,
    ) -> Option<std::sync::Arc<game_audio::SoundData>> {
        let path = self.sounds.place(self.folder, written);
        let read = match music {
            Some(rate) => self.library.music(self.ctx, &path, rate),
            None => self.library.get(self.ctx, &path),
        };
        match read {
            None => self.missing = true,
            Some(Ok(sound)) => return Some(sound.data),
            Some(Err(error)) => {
                let words = format!("`{path}` cannot be played: {error}");
                self.problem.get_or_insert(words);
            }
        }
        None
    }
}

impl Playing {
    fn new(mut engine: AudioEngine, bank: &SoundBank) -> Result<Self, AudioError> {
        let events = EventSystem::new(bank.events.clone(), SEED, &mut engine)?;
        let music = MusicSystem::new(engine.sample_rate(), SEED);
        Ok(Self {
            engine,
            events,
            music,
            pieces: MusicBank::default(),
            sounds: 0,
            stale: false,
        })
    }

    /// Gives the music system these segments and all rules between them.
    fn put_music(
        &mut self,
        bank: &MusicBank,
        names: &BTreeSet<String>,
        shelf: &mut Shelf<'_>,
    ) -> Result<(), AudioError> {
        let rate = self.engine.sample_rate();
        for name in names {
            let Some(def) = bank.segments.get(name) else {
                continue;
            };
            let mut clips = BTreeMap::new();
            for layer in &def.layers {
                if let Some(clip) = shelf.take(&layer.sound, Some(rate)) {
                    clips.insert(layer.sound.as_str(), clip);
                }
            }
            if let Some(piece) = def.piece(rate, |sound| clips.get(sound).cloned()) {
                let fade = Some(FADE);
                let goes_on = self.music.follow_segment(piece, fade, &mut self.engine)?;
                self.stale |= !goes_on;
            }
        }
        self.music.clear_transition_rules();
        for def in &bank.transitions {
            let mut clips = BTreeMap::new();
            let bridge = def.bridge.as_ref().map(|(sound, _)| sound);
            for sound in def.stinger.iter().chain(bridge) {
                if let Some(clip) = shelf.take(sound, None) {
                    clips.insert(sound.as_str(), clip);
                }
            }
            let rule = def.rule(rate, |sound| clips.get(sound).cloned());
            self.music.add_transition_rule(rule);
        }
        Ok(())
    }

    /// Music has no values of its own to begin with.
    fn tell_music(
        &mut self,
        bank: &SoundBank,
        values: &BTreeMap<String, f32>,
    ) -> Result<(), AudioError> {
        for def in bank.events.params.values() {
            let value = values.get(&def.name).copied().unwrap_or(def.default);
            let engine = &mut self.engine;
            (self.music).set_param(def.name.clone(), value, Some(FADE), engine)?;
        }
        Ok(())
    }
}

/// Everything that a step of the trial needs.
pub struct Now<'a> {
    pub ctx: &'a Context,
    pub library: &'a mut Library,
    pub sounds: Sounds<'a>,
    pub bank: &'a SoundBank,
    /// Path of the bank.
    pub path: &'a str,
    pub revision: u64,
    /// Someone is dragging a value.
    pub changing: bool,
}

pub fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl Default for Trial {
    fn default() -> Self {
        Self {
            open: None,
            opening: None,
            playing: None,
            waiting: None,
            event: None,
            tune: None,
            revision: None,
            distance: 0.0,
            turned: 0.0,
            values: BTreeMap::new(),
            states: BTreeMap::new(),
            snapshot: None,
            loudness: 0.0,
            problem: None,
        }
    }
}

impl Trial {
    pub fn new(open: Open) -> Self {
        Self {
            open: Some(open),
            ..Self::default()
        }
    }

    /// Opens an engine. `None` while that takes its time.
    fn opened(&mut self, ctx: &Context) -> Result<Option<AudioEngine>, String> {
        if let Some(open) = &mut self.open {
            return open().map(Some);
        }
        let opening = self.opening.get_or_insert_with(|| live(ctx));
        let opened = match opening.try_recv() {
            Err(TryRecvError::Empty) => return Ok(None),
            Ok(opened) => opened.map(Some),
            Err(TryRecvError::Disconnected) => Err("it did not open".to_owned()),
        };
        self.opening = None;
        opened.map_err(|problem| format!("There is no sound: {problem}"))
    }

    /// The event that is heard, or about to be.
    pub fn event(&self) -> Option<&str> {
        match (&self.waiting, &self.event) {
            (Some(Tune::Event(name)), _) | (_, Some((name, _))) => Some(name),
            _ => None,
        }
    }

    /// The segment, playlist or state that is heard, or about to be.
    pub fn music(&self) -> Option<&str> {
        match (&self.waiting, &self.tune) {
            (Some(Tune::Music(name)), _) | (_, Some(name)) => Some(name),
            _ => None,
        }
    }

    pub fn is_silent(&self) -> bool {
        self.event().is_none() && self.music().is_none()
    }

    pub fn waits(&self) -> bool {
        self.waiting.is_some()
    }

    /// The computer's output is being opened.
    pub fn opens(&self) -> bool {
        self.opening.is_some()
    }

    pub fn engine(&mut self) -> Option<&mut AudioEngine> {
        self.playing.as_mut().map(|playing| &mut playing.engine)
    }

    /// Files that the event plays, as the bank writes them, with the seconds
    /// since each began.
    pub fn heard(&self) -> Vec<(&str, f64)> {
        let (Some(playing), Some((_, id))) = (&self.playing, &self.event) else {
            return Vec::new();
        };
        let now = playing.engine.frame();
        let rate = f64::from(playing.engine.sample_rate());
        let sounds = playing.events.instance_sounds(*id);
        let begun = sounds.filter(|(_, start)| *start <= now);
        begun
            .map(|(path, start)| (path, (now - start) as f64 / rate))
            .collect()
    }

    /// The segment that plays and the seconds since it began.
    pub fn position(&self) -> Option<(&str, f64)> {
        let playing = self.playing.as_ref()?;
        let (name, passed) = playing.music.position(playing.engine.frame())?;
        let rate = f64::from(playing.engine.sample_rate());
        Some((name, passed as f64 / rate))
    }

    /// The segment that comes next, and in how many seconds.
    pub fn next(&self) -> Option<(&str, f64)> {
        let playing = self.playing.as_ref()?;
        let (name, start) = playing.music.next()?;
        let left = start.saturating_sub(playing.engine.frame());
        Some((name, left as f64 / f64::from(playing.engine.sample_rate())))
    }

    pub fn value(&self, bank: &SoundBank, name: &str) -> f32 {
        let known = bank.events.params.get(name);
        let start = known.map_or(0.0, |def| def.default);
        self.values.get(name).copied().unwrap_or(start)
    }

    pub fn set(&mut self, name: &str, value: f32) {
        self.values.insert(name.to_owned(), value);
        let Some(playing) = &mut self.playing else {
            return;
        };
        let engine = &mut playing.engine;
        let events = playing.events.set_global_param(name, value, engine);
        let music = playing.music.set_param(name, value, Some(FADE), engine);
        self.note(events.and(music));
    }

    pub fn state(&self, name: &str) -> Option<&str> {
        self.states.get(name).map(String::as_str)
    }

    /// Counts for events that start after this, as in a game.
    pub fn set_state(&mut self, name: &str, value: &str) {
        self.states.insert(name.to_owned(), value.to_owned());
        if let Some(playing) = &mut self.playing {
            playing.events.set_state(name, value);
        }
    }

    /// Puts the ear at another distance.
    pub fn go(&mut self, distance: f32) {
        self.distance = distance;
        self.put();
    }

    /// Turns the front of the sound away from the ear by an angle in radians.
    pub fn turn(&mut self, angle: f32) {
        self.turned = angle;
        self.put();
    }

    fn put(&mut self) {
        let (at, facing) = place(self.distance, self.turned);
        if let (Some(playing), Some((_, id))) = (&mut self.playing, &self.event) {
            let engine = &mut playing.engine;
            let done = playing.events.set_instance_place(*id, at, facing, engine);
            self.note(done);
        }
    }

    pub fn snapshot(&self) -> Option<&str> {
        self.snapshot.as_ref().map(|(name, _)| name.as_str())
    }

    /// Hear everything as a snapshot has it, or as it is without one.
    pub fn choose_snapshot(&mut self, bank: &SoundBank, name: Option<&str>) {
        let chosen = name.and_then(|name| {
            let def = bank.snapshots.get(name)?;
            Some((name.to_owned(), def.clone()))
        });
        let fade = chosen.as_ref().map(|(_, def)| def.default_fade_secs);
        self.snapshot = chosen;
        self.mix(fade.unwrap_or(0.25));
    }

    /// Sets the mixer to the snapshot. What that leaves out is as it is in a
    /// new engine.
    fn mix(&mut self, seconds: f32) {
        let Some(playing) = &mut self.playing else {
            return;
        };
        let engine = &mut playing.engine;
        let fade = Some((seconds * engine.sample_rate() as f32) as u32);
        let now = self.snapshot.as_ref().map(|(_, def)| def);
        let mut done = Ok(());
        for name in BUSES {
            let Some(bus) = engine.bus_id_by_name(name) else {
                continue;
            };
            let set = now.and_then(|now| {
                let mut buses = now.buses.iter();
                buses.find(|(bus, _)| bus.eq_ignore_ascii_case(name))
            });
            let set = set.map(|(_, set)| set.clone()).unwrap_or_default();
            done = done
                .and_then(|()| engine.set_bus_volume(bus, set.volume.unwrap_or(1.0), fade))
                .and_then(|()| engine.set_bus_mute(bus, set.mute.unwrap_or(false), fade))
                .and_then(|()| engine.set_bus_low_pass(bus, set.low_pass_hz.flatten()))
                .and_then(|()| engine.set_bus_reverb_send(bus, set.reverb_send.unwrap_or(0.0)));
        }
        self.note(done);
    }

    fn note(&mut self, done: Result<(), AudioError>) {
        if let Err(error) = done {
            self.problem = Some(error.to_string());
        }
    }

    /// Play this as soon as its sounds are read. Music that plays goes over to
    /// it as the transitions of the bank say.
    pub fn play(&mut self, tune: Tune) {
        self.problem = None;
        self.waiting = Some(tune);
    }

    pub fn stop(&mut self) {
        self.waiting = None;
        let (event, tune) = (self.event.take(), self.tune.take());
        let Some(playing) = &mut self.playing else {
            return;
        };
        let engine = &mut playing.engine;
        let mut done = Ok(());
        if let Some((_, id)) = event {
            done = playing.events.stop_instance(id, Some(FADE), engine);
        }
        if tune.is_some() {
            done = done.and(playing.music.stop(Some(FADE), engine));
        }
        self.note(done);
    }

    /// Follow the bank, start what is ready, and forget what has ended. Call
    /// this in every frame.
    pub fn update(&mut self, mut now: Now<'_>) {
        if let Err(error) = self.follow(&mut now) {
            self.problem = Some(error);
        }
        if let Some(tune) = self.waiting.clone()
            && let Err(error) = self.begin(&mut now, &tune)
        {
            self.waiting = None;
            self.problem = Some(error);
        }
        self.advance(now.ctx);
    }

    fn follow(&mut self, now: &mut Now<'_>) -> Result<(), String> {
        let shown = |e: AudioError| e.to_string();
        let Some(playing) = &mut self.playing else {
            return Ok(());
        };
        if self.revision != Some(now.revision) {
            self.revision = Some(now.revision);
            let engine = &mut playing.engine;
            let events = now.bank.events.clone();
            playing.events.swap_bank(events, engine).map_err(shown)?;
            playing.events.follow_bank(engine).map_err(shown)?;
            playing.tell_music(now.bank, &self.values).map_err(shown)?;
            if let Some((name, def)) = &self.snapshot {
                let new = now.bank.snapshots.get(name);
                if new != Some(def) {
                    self.snapshot = new.map(|new| (name.clone(), new.clone()));
                    self.mix(0.05);
                }
            }
        }
        let Some(playing) = &mut self.playing else {
            return Ok(());
        };
        // Read again, or music that has to be made anew.
        let version = now.library.version();
        let same = playing.pieces == now.bank.music && playing.sounds == version;
        if same || self.tune.is_none() {
            return Ok(());
        }
        let names: BTreeSet<String> = playing.music.in_use().map(str::to_owned).collect();
        let mut shelf = Shelf {
            ctx: now.ctx,
            library: now.library,
            sounds: now.sounds,
            folder: folder(now.path),
            missing: false,
            problem: None,
        };
        let there = |name: &String| now.bank.music.segments.contains_key(name);
        playing
            .put_music(&now.bank.music, &names, &mut shelf)
            .map_err(shown)?;
        if shelf.missing {
            return Ok(());
        }
        let restart = playing.stale || !names.iter().all(there);
        if restart && now.changing {
            // When the drag is over.
            return Ok(());
        }
        playing.pieces.clone_from(&now.bank.music);
        playing.sounds = version;
        if restart && let Some(tune) = self.tune.take() {
            playing
                .music
                .stop(Some(FADE), &mut playing.engine)
                .map_err(shown)?;
            playing.stale = false;
            if !now.bank.music.segments_of(&tune).is_empty() {
                self.waiting = Some(Tune::Music(tune));
            }
        }
        Ok(())
    }

    /// Starts what was asked for if all of it has been read.
    fn begin(&mut self, now: &mut Now<'_>, tune: &Tune) -> Result<(), String> {
        let shown = |e: AudioError| e.to_string();
        if self.playing.is_none() {
            let Some(engine) = self.opened(now.ctx)? else {
                return Ok(());
            };
            let playing = Playing::new(engine, now.bank).map_err(shown)?;
            self.playing = Some(playing);
            self.revision = Some(now.revision);
            self.mix(0.0);
            for (name, value) in self.values.clone() {
                self.set(&name, value);
            }
            for (name, value) in self.states.clone() {
                self.set_state(&name, &value);
            }
        }
        let Some(playing) = &mut self.playing else {
            return Ok(());
        };
        let mut shelf = Shelf {
            ctx: now.ctx,
            library: now.library,
            sounds: now.sounds,
            folder: folder(now.path),
            missing: false,
            problem: None,
        };
        match tune {
            Tune::Event(name) => {
                let Some(event) = now.bank.event(name) else {
                    self.waiting = None;
                    return Ok(());
                };
                for path in event.required_paths() {
                    if let Some(clip) = shelf.take(&path, None) {
                        playing.events.register_memory(path, clip);
                    }
                }
                if let Some(problem) = shelf.problem {
                    return Err(problem);
                }
                if shelf.missing {
                    return Ok(());
                }
                self.waiting = None;
                let (at, facing) = place(self.distance, self.turned);
                let engine = &mut playing.engine;
                if let Some((_, old)) = self.event.take() {
                    let done = playing.events.stop_instance(old, Some(FADE), engine);
                    done.map_err(shown)?;
                }
                let options = EventPlayOptions {
                    loop_override: now.bank.loop_whole_events.contains(name),
                    direction: facing,
                    ..EventPlayOptions::default()
                };
                let start = engine.frame();
                let id = (playing.events)
                    .play_with_options(name, start, Some(at), &options, engine)
                    .map_err(shown)?;
                self.event = Some((name.clone(), id));
            }
            Tune::Music(name) => {
                let names = now.bank.music.segments_of(name).into_iter().collect();
                playing
                    .put_music(&now.bank.music, &names, &mut shelf)
                    .map_err(shown)?;
                if let Some(problem) = shelf.problem {
                    return Err(problem);
                }
                if shelf.missing {
                    return Ok(());
                }
                self.waiting = None;
                if self.tune.is_none() {
                    playing.stale = false;
                }
                playing.tell_music(now.bank, &self.values).map_err(shown)?;
                if let Some(state) = now.bank.music.states.get(name) {
                    let values = state.params.iter();
                    self.values.extend(values.map(|(k, v)| (k.clone(), *v)));
                }
                // The bank's own transitions, but at once if nothing plays.
                let how = MusicStart {
                    sync: (self.tune.is_none()).then_some(SyncPoint::Immediate),
                    ..MusicStart::default()
                };
                let (music, engine) = (&mut playing.music, &mut playing.engine);
                now.bank
                    .music
                    .play(name, how, music, engine)
                    .map_err(shown)?;
                playing.pieces.clone_from(&now.bank.music);
                playing.sounds = now.library.version();
                self.tune = Some(name.clone());
            }
        }
        Ok(())
    }

    fn advance(&mut self, ctx: &Context) {
        let Some(playing) = &mut self.playing else {
            return;
        };
        let engine = &mut playing.engine;
        for event in engine.poll_events() {
            if let AudioEvent::VoiceFinished { voice_id, .. }
            | AudioEvent::VoiceStolen { voice_id, .. }
            | AudioEvent::VoiceRejected { voice_id, .. } = event
            {
                playing.events.remove_finished_voice(voice_id);
            }
        }
        let ended = |(_, id): &(String, EventInstanceId)| {
            playing.events.instance_sounds(*id).next().is_none()
        };
        if self.event.as_ref().is_some_and(ended) {
            self.event = None;
        }
        let ahead = u64::from(engine.sample_rate()) / 5;
        let done = playing.music.update(engine.frame(), ahead, engine);
        if playing.music.current_segment_id().is_none() && playing.music.next().is_none() {
            // The end of a playlist.
            self.tune = None;
        }
        let peak = engine.take_peak();
        self.note(done);
        self.loudness = peak.max(self.loudness * 0.9);
        if self.loudness < 1e-3 {
            self.loudness = 0.0;
        }
        if !self.is_silent() || self.loudness > 0.0 {
            ctx.request_repaint();
        }
    }
}

/// The place of a sound, seen from the ear, and where its front points.
fn place(distance: f32, turned: f32) -> ([f32; 3], [f32; 3]) {
    let (sin, cos) = turned.sin_cos();
    ([0.0, 0.0, -distance], [sin, 0.0, cos])
}
