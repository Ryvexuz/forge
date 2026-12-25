//! Plays a level's [`SoundCommand`]s with `game-audio`: plain sounds, event banks, interactive
//! music, mixer buses/snapshots, reverb zones, and physics raycast occlusion.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_audio::{
    AudioEngine, AudioLimits, BridgeSegment, BusId, DistanceModel, EngineConfig, EventInstanceId,
    EventPlayOptions, EventSystem, Listener, LoopRegion, MusicPlaylist, MusicSegment,
    MusicSegmentLayer, MusicSystem, OcclusionResult, PlayParams, ReverbParams, ReverbZone,
    ReverbZoneManager, SoundData, Source3D, SyncPoint, TransitionMode, TransitionRule, VoiceId,
    ZoneBounds,
};
use game_script::{EntityId, GameHost as _, MusicRequest, MusicSync, Ray, StingerRequest};
use live_link::level_document::ReverbShape;

use super::bank::{LevelSoundBanks, MusicSegmentDef};
use super::crew::Task;
use super::game::Game;
use super::picture::View;
use super::project::LoadedLevel;
use super::sound::{SoundCommand, Voice};
use super::state::World;

/// Default bus for plain sound files that do not come from an event bank.
const BUS: BusId = BusId::Effects;
/// Within this many metres a plain sound is as loud as it gets.
const NEAR: f32 = 1.0;
/// Default frames in which a stopped sound fades, so that it does not click.
const FADE: u32 = 480;
/// A sound that has to be read first and is later than this is left out, unless it goes on and on.
const LATE: Duration = Duration::from_millis(500);
/// How long a sound that was read stays without being played.
const IDLE: Duration = Duration::from_secs(60);

/// A sound file. In a level that is loaded in parts it is read when it is needed.
enum Clip {
    Loading(Task<Result<Arc<SoundData>, String>>),
    /// With when it was last needed.
    Ready(Arc<SoundData>, Instant),
    Failed,
}

/// What goes on in the music system, which may have to wait for files.
enum Score {
    Music(MusicRequest),
    Stinger(StingerRequest),
}

enum ActiveHandle {
    Plain {
        voice_id: VoiceId,
        source: Option<Source3D>,
        entity: Option<EntityId>,
    },
    Event {
        inst_id: EventInstanceId,
        pos: Option<Vec3>,
        entity: Option<EntityId>,
        base_reverb_send: f32,
    },
}

pub struct Speaker {
    engine: AudioEngine,
    level: Option<Rc<LoadedLevel>>,
    clips: BTreeMap<String, Clip>,
    /// What to play as soon as its files have been read.
    waiting: BTreeMap<u64, (Voice, Instant)>,
    /// Music that waits in the same way, in order.
    scores: VecDeque<(Score, Instant)>,
    banks: LevelSoundBanks,
    events: Option<EventSystem>,
    music: Option<MusicSystem>,
    /// Whether the music system knows how one piece follows another.
    linked: bool,
    active: BTreeMap<u64, ActiveHandle>,
    /// Tracks whether physics raycast occlusion is enabled (on by default).
    occlusion_enabled: bool,
    idle: Duration,
}

impl Speaker {
    /// Uses the computer's audio output.
    pub fn live() -> Result<Self, String> {
        let mut cfg = EngineConfig::default();
        cfg.mixer.reverb.wet_level = 0.0;
        let engine = AudioEngine::new_live(cfg);
        Ok(Self::new(engine.map_err(|e| e.to_string())?))
    }

    /// Uses an engine that is set up already, such as an offline one.
    pub fn new(engine: AudioEngine) -> Self {
        Self {
            engine,
            level: None,
            clips: BTreeMap::new(),
            waiting: BTreeMap::new(),
            scores: VecDeque::new(),
            banks: LevelSoundBanks::default(),
            events: None,
            music: None,
            linked: false,
            active: BTreeMap::new(),
            occlusion_enabled: true,
            idle: IDLE,
        }
    }

    pub fn engine_mut(&mut self) -> &mut AudioEngine {
        &mut self.engine
    }

    /// Enables or disables physics raycast sound occlusion (enabled by default).
    pub fn set_occlusion_enabled(&mut self, enabled: bool) {
        self.occlusion_enabled = enabled;
    }

    /// How long a sound of a level in parts stays in memory without being played. A minute, if
    /// nothing else is said.
    pub fn set_idle(&mut self, idle: Duration) {
        self.idle = idle;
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

        let now_frame = self.engine.frame();
        for command in commands {
            failed(self.carry_out(game, command, now_frame));
        }
        for error in self.collect(game, now_frame) {
            problems.push(error);
        }
        let mut failed = |result: Result<(), game_audio::AudioError>| {
            if let Err(error) = result {
                problems.push(error.to_string());
            }
        };

        // Advance scheduled music transitions / playlists.
        let lookahead = u64::from(self.engine.sample_rate()) / 15;
        if let Some(ref mut music) = self.music {
            failed(music.update(now_frame, lookahead, &mut self.engine));
        }

        // Update environmental reverb zones and physics raycast occlusion.
        self.update_environment(game.world(), view, &mut problems);

        // Frees what has ended.
        for event in self.engine.poll_events() {
            if let game_audio::AudioEvent::VoiceFinished { voice_id, .. } = event {
                if let Some(ref mut ev_sys) = self.events {
                    ev_sys.remove_finished_voice(voice_id);
                }
                self.active.retain(|_, handle| match handle {
                    ActiveHandle::Plain { voice_id: vid, .. } => *vid != voice_id,
                    ActiveHandle::Event { inst_id, .. } => self
                        .events
                        .as_ref()
                        .is_some_and(|sys| !sys.instance_voices(*inst_id).is_empty()),
                });
            }
        }
        problems
    }

    /// Prepares the event and music systems of the level, and decodes its sounds, unless it is
    /// loaded in parts.
    fn read(&mut self, game: &Game) -> Vec<String> {
        self.clips.clear();
        self.waiting.clear();
        self.scores.clear();
        self.active.clear();
        self.events = None;
        self.music = None;
        self.linked = false;

        let level = &game.world().level;
        self.banks = level.banks.clone();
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

        let seed = game.seed();
        if let Some(ref merged) = self.banks.merged_events {
            match EventSystem::new(merged.clone(), seed, &mut self.engine) {
                Ok(sys) => self.events = Some(sys),
                Err(error) => problems.push(format!("sound bank init failed: {error}")),
            }
        }
        if !self.banks.music.segments.is_empty() {
            let seed = seed ^ 0x4D55_5349_4300;
            self.music = Some(MusicSystem::new(self.engine.sample_rate(), seed));
        }
        problems
    }

    /// Reads those of the sounds that are not here, beside the game. Tells whether nothing has to
    /// be waited for. What cannot be read is not waited for: that has been reported.
    fn have(&mut self, game: &Game, sounds: &BTreeSet<String>) -> bool {
        let mut all = true;
        for name in sounds {
            if !self.clips.contains_key(name) {
                self.fetch(game, name);
            }
            match self.clips.get_mut(name) {
                Some(Clip::Ready(_, used)) => *used = Instant::now(),
                Some(Clip::Loading(_)) => all = false,
                Some(Clip::Failed) | None => {}
            }
        }
        all
    }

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

    fn clip(&self, name: &str) -> Option<Arc<SoundData>> {
        match self.clips.get(name)? {
            Clip::Ready(clip, _) => Some(clip.clone()),
            _ => None,
        }
    }

    /// The files behind the name of a sound, which may be an event of a bank.
    fn files_of(&self, sound: &str) -> BTreeSet<String> {
        let events = self.events.iter().flat_map(|sys| &sys.bank().events);
        let mut events = events.filter(|(name, _)| *name == sound);
        match events.next() {
            Some((_, event)) => event.required_paths(),
            None => BTreeSet::from([sound.to_owned()]),
        }
    }

    /// Takes in what was read, plays what waited for it and frees what nobody hears.
    fn collect(&mut self, game: &Game, now_frame: u64) -> Vec<String> {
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
        for (handle, (voice, since)) in std::mem::take(&mut self.waiting) {
            let endless = voice.looping || self.banks.event_loops(&voice.sound);
            if !self.have(game, &self.files_of(&voice.sound)) {
                self.waiting.insert(handle, (voice, since));
            } else if (endless || since.elapsed() < LATE)
                && let Err(error) = self.start(handle, &voice, now_frame)
            {
                problems.push(error.to_string());
            }
        }
        if let Err(error) = self.play_scores(game, now_frame) {
            problems.push(error.to_string());
        }
        let parts = |level: &Rc<LoadedLevel>| level.document.world.parts.is_some();
        if self.level.as_ref().is_some_and(parts) {
            self.forget();
        }
        problems
    }

    /// Frees what has not been needed for a while. What still plays keeps its sound.
    fn forget(&mut self) {
        let segments = &self.banks.music.segments;
        for id in self.music.iter().flat_map(MusicSystem::in_use) {
            for layer in segments.get(id).iter().flat_map(|segment| &segment.layers) {
                if let Some(Clip::Ready(_, used)) = self.clips.get_mut(&layer.sound) {
                    *used = Instant::now();
                }
            }
        }
        self.clips.retain(|name, clip| {
            let keep = !matches!(clip, Clip::Ready(_, used) if used.elapsed() >= self.idle);
            if !keep {
                if let Some(events) = &mut self.events {
                    events.unregister(name);
                }
                if let Some(music) = &mut self.music {
                    let with = |segment: &MusicSegmentDef| {
                        let mut layers = segment.layers.iter();
                        layers.any(|layer| layer.sound == *name)
                    };
                    for (id, _) in segments.iter().filter(|(_, segment)| with(segment)) {
                        music.remove_segment(id);
                    }
                }
            }
            keep
        });
    }

    fn secs_to_frames(&self, secs: Option<f32>) -> Option<u32> {
        secs.map(|s| (s.max(0.0) * self.engine.sample_rate() as f32).round() as u32)
    }

    fn carry_out(
        &mut self,
        game: &Game,
        command: SoundCommand,
        now_frame: u64,
    ) -> Result<(), game_audio::AudioError> {
        match command {
            SoundCommand::Start(handle, voice) => {
                if self.have(game, &self.files_of(&voice.sound)) {
                    return self.start(handle, &voice, now_frame);
                }
                self.waiting.insert(handle, (voice, Instant::now()));
                Ok(())
            }
            SoundCommand::Move(handle, to) if self.waiting.contains_key(&handle) => {
                if let Some((voice, _)) = self.waiting.get_mut(&handle) {
                    voice.at = voice.at.map(|_| to);
                }
                Ok(())
            }
            SoundCommand::Move(handle, to) => match self.active.get_mut(&handle) {
                Some(ActiveHandle::Plain {
                    voice_id,
                    source: Some(source),
                    ..
                }) => {
                    source.position = to.to_array();
                    self.engine.set_voice_spatial(*voice_id, *source)
                }
                Some(ActiveHandle::Event { inst_id, pos, .. }) => {
                    *pos = Some(to);
                    if let Some(ref mut sys) = self.events {
                        sys.set_instance_position(*inst_id, to.to_array(), &mut self.engine)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            },
            SoundCommand::Stop(handle) => self.stop_handle(handle, Some(FADE)),
            SoundCommand::StopFade(handle, secs) => {
                let frames = self.secs_to_frames(Some(secs));
                self.stop_handle(handle, frames)
            }
            SoundCommand::SetParam {
                name,
                value,
                handle,
            } => {
                if let Some(h) = handle {
                    if let Some((voice, _)) = self.waiting.get_mut(&h) {
                        voice.params.push((name, value));
                    } else if let Some(ActiveHandle::Event { inst_id, .. }) = self.active.get(&h)
                        && let Some(ref mut sys) = self.events
                    {
                        sys.set_instance_param(*inst_id, name, value, &mut self.engine)?;
                    }
                } else {
                    if let Some(ref mut sys) = self.events {
                        sys.set_global_param(name.clone(), value, &mut self.engine)?;
                    }
                    if let Some(ref mut music) = self.music {
                        music.set_param(name, value, Some(FADE), &mut self.engine)?;
                    }
                }
                Ok(())
            }
            SoundCommand::SetState {
                name,
                value,
                handle: _,
            } => {
                if let Some(ref mut sys) = self.events {
                    sys.set_state(name, value);
                }
                Ok(())
            }
            SoundCommand::Music(req) => {
                self.set_music_params(&req)?;
                self.scores.push_back((Score::Music(req), Instant::now()));
                self.play_scores(game, now_frame)
            }
            SoundCommand::StopMusic(fade) => {
                self.scores
                    .retain(|(score, _)| matches!(score, Score::Stinger(_)));
                let frames = self.secs_to_frames(fade).or(Some(FADE));
                if let Some(ref mut music) = self.music {
                    music.stop(frames, &mut self.engine)?;
                }
                Ok(())
            }
            SoundCommand::Stinger(req) => {
                self.scores.push_back((Score::Stinger(req), Instant::now()));
                self.play_scores(game, now_frame)
            }
            SoundCommand::BusVolume { bus, volume, fade } => {
                if let Some(id) = self.engine.bus_id_by_name(&bus) {
                    let frames = self.secs_to_frames(fade);
                    self.engine.set_bus_volume(id, volume, frames)?;
                }
                Ok(())
            }
            SoundCommand::Snapshot { name, fade } => self.handle_snapshot(&name, fade),
            SoundCommand::StopAll => {
                self.waiting.clear();
                self.scores.clear();
                self.active.clear();
                if let Some(ref mut music) = self.music {
                    let _ = music.stop(Some(FADE), &mut self.engine);
                }
                self.engine.stop_all(Some(FADE))
            }
        }
    }

    fn stop_handle(
        &mut self,
        handle: u64,
        fade_frames: Option<u32>,
    ) -> Result<(), game_audio::AudioError> {
        self.waiting.remove(&handle);
        match self.active.remove(&handle) {
            Some(ActiveHandle::Plain { voice_id, .. }) => {
                self.engine.stop_voice(voice_id, fade_frames)
            }
            Some(ActiveHandle::Event { inst_id, .. }) => {
                if let Some(ref mut sys) = self.events {
                    sys.stop_instance(inst_id, fade_frames, &mut self.engine)?;
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn start(
        &mut self,
        handle: u64,
        voice: &Voice,
        now_frame: u64,
    ) -> Result<(), game_audio::AudioError> {
        // 1. Prefer an event from the level's sound banks if defined.
        for name in self.files_of(&voice.sound) {
            if let (Some(clip), Some(sys)) = (self.clip(&name), &mut self.events) {
                sys.register_memory(name, clip);
            }
        }
        if self.banks.has_event(&voice.sound)
            && let Some(ref mut sys) = self.events
        {
            let loop_override =
                voice.looping || self.banks.loop_whole_events.contains(&voice.sound);
            let range_override = (voice.range > 0.0).then_some(voice.range);
            let opts = EventPlayOptions {
                volume_scale: voice.volume,
                pitch_scale: voice.pitch,
                loop_override,
                range_override,
                local_params: &voice.params,
                local_states: &voice.states,
                seed_override: Some(voice.seed),
            };
            let pos = voice.at.map(Vec3::to_array);
            let base_reverb_send = sys
                .bank()
                .events
                .get(&voice.sound)
                .map_or(0.0, |e| e.reverb_send);
            let inst_id =
                sys.play_with_options(&voice.sound, now_frame, pos, &opts, &mut self.engine)?;
            self.active.insert(
                handle,
                ActiveHandle::Event {
                    inst_id,
                    pos: voice.at,
                    entity: voice.entity,
                    base_reverb_send,
                },
            );
            return Ok(());
        }

        // 2. Fall back to plain sound asset.
        let Some(clip) = self.clip(&voice.sound) else {
            // Reported when it was read.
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
        let vid = self.engine.alloc_voice_id();
        let mut params = PlayParams::new(vid);
        params.bus = BUS;
        params.gain = voice.volume;
        params.pitch = voice.pitch;
        params.spatial = voice.at.map(place);
        params.loop_region = voice
            .looping
            .then(|| LoopRegion::new(0, clip.frames() as u64))
            .flatten();
        self.active.insert(
            handle,
            ActiveHandle::Plain {
                voice_id: vid,
                source: params.spatial,
                entity: voice.entity,
            },
        );
        self.engine.play_memory_with_params(clip, params)?;
        Ok(())
    }

    /// The pieces of music that a request may play: those of a state, of a playlist, or one.
    fn segments_of(&self, name: &str) -> Vec<String> {
        let music = &self.banks.music;
        let listed = |list: &str| {
            let list = music.playlists.get(list);
            list.map_or_else(Vec::new, |list| list.segments.clone())
        };
        match music.states.get(name) {
            Some(state) => match (&state.segment, &state.playlist) {
                (Some(segment), _) => vec![segment.clone()],
                (None, Some(list)) => listed(list),
                (None, None) => Vec::new(),
            },
            None if music.playlists.contains_key(name) => listed(name),
            None => vec![name.to_owned()],
        }
    }

    /// Plays music and stingers whose files are here. Those after one that waits wait with it.
    fn play_scores(&mut self, game: &Game, now_frame: u64) -> Result<(), game_audio::AudioError> {
        while let Some((score, since)) = self.scores.pop_front() {
            let (mut files, segments) = match &score {
                Score::Music(req) => (
                    req.stinger.iter().cloned().collect(),
                    self.segments_of(&req.name),
                ),
                Score::Stinger(req) => (BTreeSet::from([req.sound.clone()]), Vec::new()),
            };
            let music = &self.banks.music;
            let pieces = segments.iter().filter_map(|id| music.segments.get(id));
            files.extend(pieces.flat_map(|piece| piece.layers.iter().map(|l| l.sound.clone())));
            if !segments.is_empty() && !self.linked {
                for link in &music.transitions {
                    files.extend(link.stinger.iter().cloned());
                    files.extend(link.bridge.iter().map(|(sound, _)| sound.clone()));
                }
            }
            if !self.have(game, &files) {
                self.scores.push_front((score, since));
                break;
            }
            match score {
                Score::Music(req) => {
                    self.add_segments(&segments);
                    self.handle_music(&req, now_frame)?;
                }
                Score::Stinger(req) if since.elapsed() < LATE => {
                    self.handle_stinger(&req, now_frame)?;
                }
                Score::Stinger(_) => {}
            }
        }
        Ok(())
    }

    /// Tells the music system about pieces whose files are here.
    fn add_segments(&mut self, ids: &[String]) {
        let Some(mut music) = self.music.take() else {
            return;
        };
        for id in ids {
            let Some(def) = self.banks.music.segments.get(id) else {
                continue;
            };
            let layers = def.layers.iter().map(|def| {
                let clip = self.clip(&def.sound)?;
                let layer = MusicSegmentLayer::new(def.name.clone(), clip, def.gain);
                Some(match &def.param_curve {
                    Some((param, curve)) => layer.with_param_curve(param.clone(), curve.clone()),
                    None => layer,
                })
            });
            // A file that cannot be read has been reported.
            let Some(layers) = layers.collect::<Option<Vec<_>>>() else {
                continue;
            };
            let Some(first) = layers.first() else {
                continue;
            };
            let length = def.length_frames.unwrap_or(first.clip.frames() as u64);
            let mut piece =
                MusicSegment::new(id.clone(), def.bpm, def.time_sig, length.max(1), layers);
            piece.markers.extend(def.markers.iter().copied());
            music.add_segment(piece);
        }
        if !ids.is_empty() && !std::mem::replace(&mut self.linked, true) {
            let rate = self.engine.sample_rate() as f32;
            for link in &self.banks.music.transitions {
                let fade_frames = (link.fade_secs * rate).round() as u32;
                let bridge = link.bridge.as_ref().and_then(|(sound, gain)| {
                    let clip = self.clip(sound)?;
                    Some(BridgeSegment {
                        length_frames: clip.frames() as u64,
                        clip,
                        gain: *gain,
                    })
                });
                music.add_transition_rule(TransitionRule {
                    from: link.from.clone(),
                    to: link.to.clone(),
                    sync: link.sync,
                    mode: match fade_frames {
                        0 => TransitionMode::Cut,
                        fade_frames => TransitionMode::Crossfade { fade_frames },
                    },
                    stinger: link.stinger.as_deref().and_then(|sound| self.clip(sound)),
                    bridge,
                    match_position: link.match_position,
                });
            }
        }
        self.music = Some(music);
    }

    /// Sets what a named state of the music says about its layers.
    fn set_music_params(&mut self, req: &MusicRequest) -> Result<(), game_audio::AudioError> {
        let fade = self.secs_to_frames(req.fade).or(Some(FADE));
        if let Some(state) = self.banks.music.states.get(&req.name)
            && let Some(music) = &mut self.music
        {
            for (name, value) in &state.params {
                music.set_param(name.clone(), *value, fade, &mut self.engine)?;
            }
        }
        Ok(())
    }

    fn handle_music(
        &mut self,
        req: &MusicRequest,
        now_frame: u64,
    ) -> Result<(), game_audio::AudioError> {
        let fade_frames = self.secs_to_frames(req.fade);
        let sync_override = req.sync.map(to_sync_point);
        let stinger_override = req.stinger.as_deref().and_then(|s| self.clip(s));
        let Some(ref mut music) = self.music else {
            return Ok(());
        };

        // 1. Named music state (optionally switches segment/playlist).
        if let Some(state) = self.banks.music.states.get(&req.name) {
            if let Some(ref seg) = state.segment {
                if music.current_segment_id() != Some(seg.as_str()) {
                    music.request_segment_with_override(
                        seg,
                        now_frame,
                        sync_override,
                        fade_frames,
                        stinger_override,
                        &mut self.engine,
                    )?;
                }
            } else if let Some(ref pl_name) = state.playlist
                && let Some(pl) = self.banks.music.playlists.get(pl_name)
            {
                music.start_playlist(
                    MusicPlaylist {
                        entries: pl.segments.clone(),
                        mode: pl.mode,
                    },
                    now_frame,
                    &mut self.engine,
                )?;
            }
            return Ok(());
        }

        // 2. Named playlist.
        if let Some(pl) = self.banks.music.playlists.get(&req.name) {
            music.start_playlist(
                MusicPlaylist {
                    entries: pl.segments.clone(),
                    mode: pl.mode,
                },
                now_frame,
                &mut self.engine,
            )?;
            return Ok(());
        }

        // 3. Named segment.
        if self.banks.music.segments.contains_key(&req.name) {
            music.request_segment_with_override(
                &req.name,
                now_frame,
                sync_override,
                fade_frames,
                stinger_override,
                &mut self.engine,
            )?;
        }
        Ok(())
    }

    fn handle_stinger(
        &mut self,
        req: &StingerRequest,
        now_frame: u64,
    ) -> Result<(), game_audio::AudioError> {
        let Some(clip) = self.clip(&req.sound) else {
            return Ok(());
        };
        let sync = to_sync_point(req.sync);
        if let Some(ref mut music) = self.music {
            music.trigger_stinger(clip, sync, req.volume, now_frame, &mut self.engine)?;
        } else {
            let vid = self.engine.alloc_voice_id();
            let mut p = PlayParams::new(vid);
            p.bus = BusId::Music;
            p.gain = req.volume;
            p.start_frame = now_frame;
            self.engine.play_memory_with_params(clip, p)?;
        }
        Ok(())
    }

    fn handle_snapshot(
        &mut self,
        name: &str,
        fade_override: Option<f32>,
    ) -> Result<(), game_audio::AudioError> {
        let Some(snap) = self.banks.snapshots.get(name).cloned() else {
            return Ok(());
        };
        let fade_secs = fade_override.unwrap_or(snap.default_fade_secs);
        let fade_frames = self.secs_to_frames(Some(fade_secs));
        for (bus_name, settings) in &snap.buses {
            let Some(bus) = self.engine.bus_id_by_name(bus_name) else {
                continue;
            };
            if let Some(vol) = settings.volume {
                self.engine.set_bus_volume(bus, vol, fade_frames)?;
            }
            if let Some(mute) = settings.mute {
                self.engine.set_bus_mute(bus, mute, fade_frames)?;
            }
            if let Some(lpf) = settings.low_pass_hz {
                self.engine.set_bus_low_pass(bus, lpf)?;
            }
            if let Some(send) = settings.reverb_send {
                self.engine.set_bus_reverb_send(bus, send)?;
            }
        }
        Ok(())
    }

    /// Syncs level `reverb` zone components into `ReverbZoneManager` and runs physics raycast
    /// occlusion for every active spatial voice.
    fn update_environment(&mut self, world: &World, view: &View, problems: &mut Vec<String>) {
        // 1. Rebuild reverb zone list from live entities.
        let zones = self.engine.reverb_zones_mut();
        *zones = ReverbZoneManager::new(ReverbParams {
            wet_level: 0.0,
            ..ReverbParams::default()
        });
        let mut has_zones = false;
        for (id, entity) in world.entities().iter() {
            let Some(ref rev) = entity.components.reverb else {
                continue;
            };
            has_zones = true;
            let at = entity.world();
            let scale = at.scale.abs();
            let center = at.translation.to_array();
            let bounds = match rev.shape {
                ReverbShape::Sphere { radius } => ZoneBounds::Sphere {
                    center,
                    radius: radius * scale.x.max(scale.y).max(scale.z),
                },
                ReverbShape::Box(size) => {
                    let half = [
                        size[0] * 0.5 * scale.x,
                        size[1] * 0.5 * scale.y,
                        size[2] * 0.5 * scale.z,
                    ];
                    ZoneBounds::Aabb {
                        min: [
                            center[0] - half[0],
                            center[1] - half[1],
                            center[2] - half[2],
                        ],
                        max: [
                            center[0] + half[0],
                            center[1] + half[1],
                            center[2] + half[2],
                        ],
                    }
                }
            };
            zones.add_zone(ReverbZone {
                id: id as u32,
                bounds,
                priority: rev.priority,
                fade_distance: rev.fade,
                wet_send: rev.send,
                params: ReverbParams {
                    decay_secs: rev.decay,
                    damping: rev.damping,
                    pre_delay_ms: 15.0,
                    wet_level: rev.wet,
                    room_size: (rev.decay / 2.0).clamp(0.4, 2.0),
                },
            });
        }

        let listener_pos = view.eye.to_array();
        let (listener_reverb, listener_zone_send) =
            self.engine.reverb_zones_mut().evaluate(listener_pos);
        if has_zones && let Err(e) = self.engine.set_reverb_params(listener_reverb) {
            problems.push(e.to_string());
        }

        // 2. Update per-voice reverb send and physics raycast occlusion.
        let mut updates: Vec<(VoiceId, Vec3, Option<EntityId>, f32)> = Vec::new();
        for handle in self.active.values() {
            match handle {
                ActiveHandle::Plain {
                    voice_id,
                    source: Some(src),
                    entity,
                } => {
                    updates.push((*voice_id, Vec3::from_array(src.position), *entity, 0.0));
                }
                ActiveHandle::Event {
                    inst_id,
                    pos: Some(pos),
                    entity,
                    base_reverb_send,
                } => {
                    if let Some(ref sys) = self.events {
                        for vid in sys.instance_voices(*inst_id) {
                            updates.push((vid, *pos, *entity, *base_reverb_send));
                        }
                    }
                }
                _ => {}
            }
        }

        for (vid, src_pos, ignore_entity, base_send) in updates {
            if has_zones {
                let (_, src_zone_send) =
                    self.engine.reverb_zones_mut().evaluate(src_pos.to_array());
                let send = base_send.max(src_zone_send).max(listener_zone_send);
                if let Err(e) = self.engine.set_voice_reverb_send(vid, send) {
                    problems.push(e.to_string());
                }
            }
            if self.occlusion_enabled {
                let occ = raycast_occlusion(world, view.eye, src_pos, ignore_entity);
                if let Err(e) = self.engine.set_voice_occlusion(vid, occ) {
                    problems.push(e.to_string());
                }
            }
        }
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

fn to_sync_point(sync: MusicSync) -> SyncPoint {
    match sync {
        MusicSync::Immediate => SyncPoint::Immediate,
        MusicSync::NextBeat => SyncPoint::NextBeat,
        MusicSync::NextBar => SyncPoint::NextBar,
        MusicSync::Grid(div) => SyncPoint::NextGrid {
            subdivisions_per_beat: div.max(1),
        },
        MusicSync::Marker(id) => SyncPoint::NextMarker(id),
        // SegmentEnd maps cleanly to NextBar when not handled by playlist end.
        MusicSync::SegmentEnd => SyncPoint::NextBar,
    }
}

/// Casts a physics ray from the listener eye to the sound source (ignoring the source entity
/// itself) and returns smooth attenuation + low-pass occlusion when solid geometry blocks the path.
fn raycast_occlusion(
    world: &World,
    eye: Vec3,
    source: Vec3,
    ignore_entity: Option<EntityId>,
) -> OcclusionResult {
    let delta = source - eye;
    let dist = delta.length();
    if dist < 0.25 {
        return OcclusionResult::unobstructed();
    }
    let dir = delta / dist;
    // Start slightly ahead of the eye so the listener's own collider is skipped, and stop just
    // before the source so a surface-mounted emitter does not occlude itself.
    let start_offset = 0.2_f32.min(dist * 0.25);
    let max_dist = (dist - start_offset - 0.15).max(0.0);
    if max_dist <= 0.01 {
        return OcclusionResult::unobstructed();
    }
    let ray = Ray {
        origin: eye + dir * start_offset,
        direction: dir,
        max_distance: max_dist,
        ignore: ignore_entity,
    };
    if world.raycast(ray).is_some() {
        OcclusionResult::from_factor(1.0, -12.0, 900.0)
    } else {
        OcclusionResult::unobstructed()
    }
}
