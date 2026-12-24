//! Offline stereo takes. All public times are absolute timeline ticks except
//! the clip length and the source offset passed to `place`.
//!
//! A project has a document format. `Format::V1` projects behave exactly as
//! before (30 s, 16 tracks, one CLAP insert, `BSDAW1LE`). `Format::V2`
//! projects (`new_v2` or `upgrade`) add MIDI tracks, per-track CLAP insert
//! chains and a 10-minute duration, and save as `BSDAW2LE`.
//!
//! V2 projects may also hold named aux return buses (an optional delay with
//! feedback, gain and mute) fed by automated pre- or post-fader track sends.
//! They are saved in an optional trailing section, so documents without
//! buses keep their exact `BSDAW2LE` bytes. Bus returns render as extra
//! stems after the track stems. MIDI tracks import from and export to
//! Standard MIDI Files (`.mid`).
//!
//! [`Project::export_flac_matroska`] optionally writes the master and every
//! stem to disk as lossless stereo PCM16 FLAC in Matroska.
mod flac_export;
mod insert;
mod media_take;
mod render;
mod storage;

pub use flac_export::{
    DEFAULT_FLAC_CHUNK_FRAMES, FlacExportError, FlacExportOptions, FlacExportReport,
    MAX_FLAC_CHUNK_FRAMES, export_stem_render_to_flac_matroska,
};
pub use media_take::{FlacTakeImportReport, FlacTakeRequest, MediaTakeError, SampleRange};
pub use render::StemRender;

use crate::smf::{Smf, SmfFormat, SmfTrack, TempoChange};
use crate::{AutomationLane, DawSession, MidiClip, MidiNote, decode_pcm16_wav};
use std::sync::atomic::{AtomicU64, Ordering};
use timeline::time::Time;

const RATE: u32 = 48000;
const MAX_FRAMES: usize = 30 * RATE as usize;
const MAX_TRACKS: usize = 16;
const MAX_TOTAL: usize = 8_000_000;
const MAX_EVENTS: usize = 256;
/// Upper bound of any time on the shared clock, in samples (v2's maximum).
const MAX_FRAMES_ANY: usize = 600 * RATE as usize;
/// Inserts in one track's chain (v2).
const MAX_CHAIN: usize = 8;
/// Aux return buses in one project (v2).
const MAX_AUX_BUSES: usize = 16;
/// Track-to-bus sends in one project (v2).
const MAX_SENDS: usize = 256;
/// `.mid` export: 24000 ticks per quarter at 120 BPM is one tick per 48 kHz
/// sample, so exported note edges are sample-exact.
const SMF_EXPORT_DIVISION: u16 = 24_000;
const SMF_EXPORT_TEMPO: u32 = 500_000;
type Result<T> = std::result::Result<T, String>;
type Frame = [i16; 2];

/// Document format of a [`Project`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `BSDAW1LE`: up to 30 s and 16 takes, one CLAP insert, no MIDI tracks.
    V1,
    /// `BSDAW2LE`: up to 10 minutes and 64 tracks, MIDI tracks, and per-track
    /// insert chains of up to eight CLAP plugins (64 per project).
    V2,
}

/// Size limits per format. Duration times track count bounds render memory.
#[derive(Clone, Copy)]
struct Caps {
    frames: usize,
    tracks: usize,
    total: usize,
    inserts: usize,
}

impl Format {
    const fn caps(self) -> Caps {
        match self {
            Self::V1 => Caps {
                frames: MAX_FRAMES,
                tracks: MAX_TRACKS,
                total: MAX_TOTAL,
                inserts: 1,
            },
            Self::V2 => Caps {
                frames: MAX_FRAMES_ANY,
                tracks: 64,
                total: 32_000_000,
                inserts: 64,
            },
        }
    }
}

reflect::reflect! {
    #[reflect(version=1)]
    pub struct Point { pub tick:i64, pub value:f64 }
}
reflect::reflect! {
    #[reflect(version=1)]
    pub struct Event { pub tick:i64,pub param:u64,pub value:f64 }
}
reflect::reflect! {
    #[reflect(version=1)]
    pub struct Strip {
        pub pan:f64,pub mute:bool,pub gain:Vec<Point>,pub send:Vec<Point>,
        pub delay_samples:u64,pub feedback:f64
    }
}
impl Default for Strip {
    fn default() -> Self {
        Self {
            pan: 0.,
            mute: false,
            gain: vec![],
            send: vec![],
            delay_samples: 0,
            feedback: 0.,
        }
    }
}
// One MIDI note. `tick` is an absolute timeline time and `length` a
// timeline duration, both whole samples. Pitch 0..=127, velocity 1..=127.
reflect::reflect! {
    #[reflect(version=1)]
    pub struct Note { pub tick:i64, pub length:i64, pub pitch:u64, pub velocity:u64 }
}
reflect::reflect! {
    #[reflect(version=1)]
    struct Take { name:String, start:i64, source_in:i64, length:i64, frames:u64, strip:Strip }
}
reflect::reflect! {
    #[reflect(version=1)]
    struct Insert { track:String,id:String,version:String,events:Vec<Event>,state_bytes:u64 }
}
reflect::reflect! {
    #[reflect(version=1)]
    struct Arrangement { duration:i64, master_gain:f64,master_mute:bool,takes:Vec<Take>,insert:Option<Insert> }
}
reflect::reflect! {
    #[reflect(version=1)]
    struct MidiTrack { name:String, strip:Strip, notes:Vec<Note> }
}
reflect::reflect! {
    #[reflect(version=2)]
    struct Song {
        duration:i64, master_gain:f64, master_mute:bool, takes:Vec<Take>,
        inserts:Vec<Insert>, midi:Vec<MidiTrack>
    }
}

// An aux return bus (v2). Its input is the sum of the sends that target it.
// With `delay_samples` > 0 the return is that input delayed, plus `feedback`
// times the return `delay_samples` earlier (a feedback echo with no dry
// path); with 0 it is the input itself and `feedback` must be 0. The return
// is scaled by `gain` (0..=4) and silenced by `mute`, then summed into the
// master. Names are unique across buses and tracks.
reflect::reflect! {
    #[reflect(version=1)]
    pub struct Bus { pub name:String, pub gain:f64, pub mute:bool, pub delay_samples:u64, pub feedback:f64 }
}
impl Bus {
    /// An unmuted unity-gain bus without delay.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            gain: 1.,
            mute: false,
            delay_samples: 0,
            feedback: 0.,
        }
    }
}
// A send from a take or MIDI track to an aux bus (v2). `level` (0..=4) is
// the send amount; non-empty `automation` (absolute timeline points, values
// 0..=4) replaces it with a sample-accurate lane. A pre-fader send taps the
// track after its insert chain and before its gain lane and pan; a
// post-fader send taps after them. A muted track sends nothing.
reflect::reflect! {
    #[reflect(version=1)]
    pub struct TrackSend { pub track:String, pub bus:String, pub level:f64, pub automation:Vec<Point>, pub pre_fader:bool }
}
impl TrackSend {
    /// A post-fader send at a constant level.
    #[must_use]
    pub fn new(track: &str, bus: &str, level: f64) -> Self {
        Self {
            track: track.into(),
            bus: bus.into(),
            level,
            automation: vec![],
            pre_fader: false,
        }
    }
}
reflect::reflect! {
    #[reflect(version=1)]
    struct Routing { buses:Vec<Bus>, sends:Vec<TrackSend> }
}

/// An embedded 48 kHz PCM16 project. Loading never opens a plugin or a source file.
pub struct Project {
    data: Song,
    format: Format,
    audio: Vec<Vec<Frame>>,
    /// Opaque insert states, concatenated in insert order.
    state: Vec<u8>,
    /// Aux buses and sends (v2); empty for every pre-existing document.
    routing: Routing,
    /// See [`Project::revision`].
    revision: u64,
}

/// A value no project in this process has had before.
fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Stereo PCM16 WAVs. Stems follow insertion order (audio takes, then MIDI
/// tracks, then aux bus returns) and precede the master controls.
pub struct Bounce {
    pub master: Vec<u8>,
    pub stems: Vec<(String, Vec<u8>)>,
}

fn sample(tick: i64) -> Result<usize> {
    let at = Time(tick);
    let frames = at.to_samples(RATE.into()).map_err(|_| "invalid time")?;
    if frames < 0
        || frames > MAX_FRAMES_ANY as i64
        || Time::from_samples(frames, RATE.into()) != Ok(at)
    {
        return Err("time must be a whole sample in the first 10 minutes".into());
    }
    Ok(frames as usize)
}
fn ticks(frames: usize, caps: Caps) -> Result<i64> {
    if frames > caps.frames {
        return Err("take too long".into());
    }
    Time::from_samples(frames as i64, RATE.into())
        .map(|t| t.0)
        .map_err(|_| "bad sample count".into())
}
fn lane(points: &[Point], frames: usize, base: f64) -> Result<AutomationLane> {
    if points.len() > MAX_EVENTS {
        return Err("automation limit".into());
    }
    let mut lane = AutomationLane::new(base);
    for p in points {
        let n = sample(p.tick)?;
        if n >= frames || !(0.0..=4.0).contains(&p.value) {
            return Err("bad automation point".into());
        }
        lane.add_point(n as u64, p.value)
            .map_err(|e| e.to_string())?;
    }
    Ok(lane)
}
fn valid_name(name: &str) -> bool {
    !(name.trim().is_empty() || name.len() > 64 || name.chars().any(char::is_control))
}
impl Strip {
    fn validate(&self, n: usize) -> Result<()> {
        if !(-1.0..=1.0).contains(&self.pan)
            || !(0.0..=0.85).contains(&self.feedback)
            || self.delay_samples >= n as u64
            || (self.delay_samples == 0 && (!self.send.is_empty() || self.feedback != 0.))
        {
            return Err("invalid pan, delay or feedback".into());
        }
        lane(&self.gain, n, 1.)?;
        lane(&self.send, n, 0.)?;
        Ok(())
    }
}
impl MidiTrack {
    fn validate(&self, n: usize) -> Result<()> {
        if !valid_name(&self.name) || self.notes.len() > MAX_EVENTS {
            return Err("invalid MIDI track name or note count".into());
        }
        for note in &self.notes {
            let (at, len) = (sample(note.tick)?, sample(note.length)?);
            if len == 0 || at + len > n || note.pitch > 127 || !(1..=127).contains(&note.velocity) {
                return Err("invalid MIDI note placement, pitch or velocity".into());
            }
        }
        self.strip.validate(n)
    }
}
impl Routing {
    fn empty() -> Self {
        Self {
            buses: vec![],
            sends: vec![],
        }
    }
    fn is_empty(&self) -> bool {
        self.buses.is_empty() && self.sends.is_empty()
    }
    fn bus(&self, name: &str) -> Option<usize> {
        self.buses.iter().position(|b| b.name == name)
    }
    fn validate(&self, song: &Song, format: Format) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        if format != Format::V2 {
            return Err("aux buses need a v2 project".into());
        }
        let n = sample(song.duration)?;
        if self.buses.len() > MAX_AUX_BUSES
            || self.sends.len() > MAX_SENDS
            || n * (song.tracks() + self.buses.len()) > format.caps().total
        {
            return Err("too many aux buses or sends".into());
        }
        for (i, b) in self.buses.iter().enumerate() {
            if !valid_name(&b.name) || self.bus(&b.name) != Some(i) || song.range(&b.name).is_ok() {
                return Err("invalid or duplicate aux bus name".into());
            }
            if !(0.0..=4.0).contains(&b.gain)
                || !(0.0..=0.85).contains(&b.feedback)
                || b.delay_samples >= n as u64
                || (b.delay_samples == 0 && b.feedback != 0.)
            {
                return Err("invalid aux bus gain, delay or feedback".into());
            }
        }
        for (i, s) in self.sends.iter().enumerate() {
            song.range(&s.track)?;
            if self.bus(&s.bus).is_none() {
                return Err("send to an unknown aux bus".into());
            }
            if self.sends[..i]
                .iter()
                .any(|o| o.track == s.track && o.bus == s.bus)
            {
                return Err("duplicate send".into());
            }
            if !(0.0..=4.0).contains(&s.level) {
                return Err("invalid send level".into());
            }
            lane(&s.automation, n, s.level)?;
        }
        Ok(())
    }
}

impl Song {
    fn from_v1(a: Arrangement) -> Self {
        Self {
            duration: a.duration,
            master_gain: a.master_gain,
            master_mute: a.master_mute,
            takes: a.takes,
            inserts: a.insert.into_iter().collect(),
            midi: vec![],
        }
    }
    fn to_v1(&self) -> Result<Arrangement> {
        if self.inserts.len() > 1 || !self.midi.is_empty() {
            return Err("a v1 document holds one insert and no MIDI tracks".into());
        }
        Ok(Arrangement {
            duration: self.duration,
            master_gain: self.master_gain,
            master_mute: self.master_mute,
            takes: self.takes.clone(),
            insert: self.inserts.first().cloned(),
        })
    }
    fn index(&self, name: &str) -> Result<usize> {
        self.takes
            .iter()
            .position(|t| t.name == name)
            .ok_or_else(|| "unknown take".into())
    }
    fn midi_index(&self, name: &str) -> Option<usize> {
        self.midi.iter().position(|m| m.name == name)
    }
    /// Visible timeline range `(start, length)` of a take or MIDI track.
    fn range(&self, name: &str) -> Result<(i64, i64)> {
        if let Ok(i) = self.index(name) {
            return Ok((self.takes[i].start, self.takes[i].length));
        }
        self.midi_index(name)
            .map(|_| (0, self.duration))
            .ok_or_else(|| "unknown track".into())
    }
    fn tracks(&self) -> usize {
        self.takes.len() + self.midi.len()
    }
    fn validate(&self, format: Format) -> Result<()> {
        let caps = format.caps();
        let n = sample(self.duration)?;
        if n == 0
            || n > caps.frames
            || !(0.0..=4.0).contains(&self.master_gain)
            || self.tracks() > caps.tracks
            || n * self.tracks() > caps.total
        {
            return Err("invalid duration, master gain or project size".into());
        }
        if format == Format::V1 && !self.midi.is_empty() {
            return Err("MIDI tracks need a v2 project".into());
        }
        let mut total = 0;
        for (i, t) in self.takes.iter().enumerate() {
            let len = sample(t.length)?;
            if !valid_name(&t.name)
                || self.index(&t.name)? != i
                || t.frames > caps.frames as u64
                || len == 0
                || sample(t.start)? + len > n
                || sample(t.source_in)? + len > t.frames as usize
            {
                return Err("invalid or duplicate take, placement or trim".into());
            }
            total += t.frames as usize;
            if total > caps.total {
                return Err("too much source audio".into());
            }
            t.strip.validate(n)?;
        }
        for (i, m) in self.midi.iter().enumerate() {
            if self.index(&m.name).is_ok() || self.midi_index(&m.name) != Some(i) {
                return Err("duplicate track name".into());
            }
            m.validate(n)?;
        }
        if self.inserts.len() > caps.inserts {
            return Err("too many CLAP inserts for this format".into());
        }
        for fx in &self.inserts {
            if self.inserts.iter().filter(|o| o.track == fx.track).count() > MAX_CHAIN {
                return Err("insert chain too long".into());
            }
            let (start, length) = self.range(&fx.track)?;
            fx.validate(start, length)?;
        }
        Ok(())
    }
}

fn floats(data: &[Frame]) -> Vec<[f64; 2]> {
    data.iter()
        .map(|f| f.map(|v| f64::from(v) / 32768.))
        .collect()
}
fn capture(take: &mut Vec<Frame>, at: usize, data: &[Frame]) -> Result<()> {
    let mut session = DawSession::new(RATE, 1, 1, 0.98);
    let id = session.add_track("Input").map_err(|e| e.to_string())?;
    let tr = session.tracks.get_mut(&id).unwrap();
    tr.armed = true;
    tr.audio_clip = floats(take);
    session
        .record_punch_in(id, at, at + data.len(), &floats(data))
        .map_err(|e| e.to_string())?;
    *take = session.tracks[&id]
        .audio_clip
        .iter()
        .map(|p| p.map(|v| (v * 32768.).round() as i16))
        .collect();
    Ok(())
}

impl Project {
    /// Identifies the saved content without reading it: while it is unchanged,
    /// [`Project::save`] returns the same bytes. No two projects share one.
    /// An edit always changes it, even a rejected edit or one that restores
    /// earlier content, so a changed revision does not prove changed bytes.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Called first by every method that takes `&mut self`.
    fn touch(&mut self) {
        self.revision = next_revision();
    }

    /// Strip settings in stem order (takes, then MIDI tracks). Use
    /// `set_strip` to validate any edits.
    pub fn strips(&self) -> impl Iterator<Item = (&str, &Strip)> {
        let takes = self.data.takes.iter().map(|t| (t.name.as_str(), &t.strip));
        takes.chain(self.data.midi.iter().map(|m| (m.name.as_str(), &m.strip)))
    }

    pub fn duration(&self) -> Time {
        Time(self.data.duration)
    }

    pub fn has_insert(&self) -> bool {
        !self.data.inserts.is_empty()
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// A v1 project: at most 30 seconds, 16 takes and one CLAP insert.
    pub fn new(duration: Time) -> Result<Self> {
        Self::with_format(duration, Format::V1)
    }

    /// A v2 project: up to 10 minutes, MIDI tracks and insert chains.
    pub fn new_v2(duration: Time) -> Result<Self> {
        Self::with_format(duration, Format::V2)
    }

    fn with_format(duration: Time, format: Format) -> Result<Self> {
        let data = Song {
            duration: duration.0,
            master_gain: 1.,
            master_mute: false,
            takes: vec![],
            inserts: vec![],
            midi: vec![],
        };
        data.validate(format)?;
        Ok(Self {
            data,
            format,
            audio: vec![],
            state: vec![],
            routing: Routing::empty(),
            revision: next_revision(),
        })
    }

    /// Switches a v1 project to the v2 format. Content is unchanged; later
    /// saves write `BSDAW2LE`. A v2 project stays v2.
    pub fn upgrade(&mut self) {
        self.touch();
        self.format = Format::V2;
    }

    /// Changes the song length. Every take, note, point and event must still fit.
    pub fn set_duration(&mut self, duration: Time) -> Result<()> {
        self.touch();
        let mut data = self.data.clone();
        data.duration = duration.0;
        self.update(data)
    }

    fn edited(&self, name: &str) -> Result<(Song, usize)> {
        Ok((self.data.clone(), self.data.index(name)?))
    }
    /// Validates a candidate song together with the current routing.
    fn check(&self, data: &Song) -> Result<()> {
        data.validate(self.format)?;
        self.routing.validate(data, self.format)
    }
    fn update(&mut self, data: Song) -> Result<()> {
        self.check(&data)?;
        self.data = data;
        Ok(())
    }
    fn added(&self, name: &str, start: Time, frames: usize) -> Result<Song> {
        if self.data.midi_index(name).is_some() {
            return Err("duplicate track name".into());
        }
        let mut data = self.data.clone();
        data.takes.push(Take {
            name: name.into(),
            start: start.0,
            source_in: 0,
            length: ticks(frames, self.format.caps())?,
            frames: frames as u64,
            strip: Strip::default(),
        });
        self.check(&data)?;
        Ok(data)
    }
    /// Check a fixed-length take against the same track, timeline and source
    /// limits as [`record`](Self::record) before opening an input device.
    pub fn validate_record(&self, name: &str, start: Time, frames: usize) -> Result<()> {
        self.added(name, start, frames).map(|_| ())
    }

    /// Record caller-supplied input frames through an armed DAW track.
    pub fn record(&mut self, name: &str, start: Time, src: &[Frame]) -> Result<()> {
        self.touch();
        let data = self.added(name, start, src.len())?;
        let mut pcm = vec![];
        capture(&mut pcm, 0, src)?;
        self.audio.push(pcm);
        self.data = data;
        Ok(())
    }
    pub fn import(&mut self, name: &str, start: Time, wav: &[u8]) -> Result<()> {
        self.touch();
        if wav.len() > 4 * self.format.caps().frames + 65536 {
            return Err("WAV exceeds take limit".into());
        }
        let (rate, pcm) = decode_pcm16_wav(wav).map_err(|e| e.to_string())?;
        if rate != RATE {
            return Err("expected 48000 Hz".into());
        }
        let data = self.added(name, start, pcm.len())?;
        self.audio.push(pcm);
        self.data = data;
        Ok(())
    }
    pub fn place(&mut self, name: &str, start: Time, source_in: Time, length: Time) -> Result<()> {
        self.touch();
        let (mut data, i) = self.edited(name)?;
        let t = &mut data.takes[i];
        t.start = start.0;
        t.source_in = source_in.0;
        t.length = length.0;
        self.update(data)
    }
    /// Replace only the visible interval, retaining both trimmed handles.
    pub fn punch(&mut self, name: &str, at: Time, src: &[Frame]) -> Result<()> {
        self.touch();
        let i = self.data.index(name)?;
        let t = &self.data.takes[i];
        let offset = sample(at.0)?
            .checked_sub(sample(t.start)?)
            .ok_or("punch before take")?;
        if src.is_empty()
            || src.len() > self.format.caps().frames
            || offset + src.len() > sample(t.length)?
        {
            return Err("outside take".into());
        }
        capture(&mut self.audio[i], sample(t.source_in)? + offset, src)
    }
    /// Sets the strip of a take or MIDI track.
    pub fn set_strip(&mut self, name: &str, strip: Strip) -> Result<()> {
        self.touch();
        let mut data = self.data.clone();
        if let Ok(i) = data.index(name) {
            data.takes[i].strip = strip;
        } else if let Some(i) = data.midi_index(name) {
            data.midi[i].strip = strip;
        } else {
            return Err("unknown track".into());
        }
        self.update(data)
    }
    pub fn set_master(&mut self, gain: f64, mute: bool) -> Result<()> {
        self.touch();
        let mut data = self.data.clone();
        data.master_gain = gain;
        data.master_mute = mute;
        self.update(data)
    }

    /// Adds a MIDI track rendered by the built-in polyphonic synth (v2).
    /// Notes may be in any order; they render additively.
    pub fn add_midi(&mut self, name: &str, notes: Vec<Note>) -> Result<()> {
        self.touch();
        if self.format != Format::V2 {
            return Err("MIDI tracks need a v2 project".into());
        }
        if self.data.index(name).is_ok() {
            return Err("duplicate track name".into());
        }
        let mut data = self.data.clone();
        data.midi.push(MidiTrack {
            name: name.into(),
            strip: Strip::default(),
            notes,
        });
        self.update(data)
    }

    /// Replaces a MIDI track's notes.
    pub fn set_notes(&mut self, name: &str, notes: Vec<Note>) -> Result<()> {
        self.touch();
        let mut data = self.data.clone();
        let i = data.midi_index(name).ok_or("unknown MIDI track")?;
        data.midi[i].notes = notes;
        self.update(data)
    }

    /// MIDI track names and notes, in stem order.
    pub fn midi_tracks(&self) -> impl Iterator<Item = (&str, &[Note])> {
        self.data
            .midi
            .iter()
            .map(|m| (m.name.as_str(), m.notes.as_slice()))
    }

    /// Adds an aux return bus (v2).
    pub fn add_aux_bus(&mut self, bus: Bus) -> Result<()> {
        self.touch();
        let mut routing = self.routing.clone();
        routing.buses.push(bus);
        self.set_routing(routing)
    }

    /// Replaces an aux bus's settings. A new name also retargets its sends.
    pub fn set_aux_bus(&mut self, name: &str, bus: Bus) -> Result<()> {
        self.touch();
        let mut routing = self.routing.clone();
        let i = routing.bus(name).ok_or("unknown aux bus")?;
        for s in routing.sends.iter_mut().filter(|s| s.bus == name) {
            s.bus.clone_from(&bus.name);
        }
        routing.buses[i] = bus;
        self.set_routing(routing)
    }

    /// Adds a send from a take or MIDI track to an aux bus (v2). One send
    /// per track and bus.
    pub fn add_track_send(&mut self, send: TrackSend) -> Result<()> {
        self.touch();
        let mut routing = self.routing.clone();
        routing.sends.push(send);
        self.set_routing(routing)
    }

    /// Removes the send from `track` to `bus`.
    pub fn remove_track_send(&mut self, track: &str, bus: &str) -> Result<()> {
        self.touch();
        let mut routing = self.routing.clone();
        let i = routing
            .sends
            .iter()
            .position(|s| s.track == track && s.bus == bus)
            .ok_or("unknown send")?;
        routing.sends.remove(i);
        self.set_routing(routing)
    }

    /// Aux buses in stem order.
    pub fn aux_buses(&self) -> &[Bus] {
        &self.routing.buses
    }

    /// Track sends in the order they were added.
    pub fn track_sends(&self) -> &[TrackSend] {
        &self.routing.sends
    }

    fn set_routing(&mut self, routing: Routing) -> Result<()> {
        if self.format != Format::V2 {
            return Err("aux buses need a v2 project".into());
        }
        routing.validate(&self.data, self.format)?;
        self.routing = routing;
        Ok(())
    }

    /// Adds one MIDI track per track of a Standard MIDI File (v2). Track `i`
    /// (from 1) is named `"{prefix} {i}"`, followed by the SMF track name if
    /// it has one, cut to 64 bytes. Note times go through the file's tempo
    /// map to the nearest sample; a note shorter than half a sample keeps one
    /// sample. All tracks are added or none. Returns the new track names.
    pub fn import_mid(&mut self, prefix: &str, bytes: &[u8]) -> Result<Vec<String>> {
        self.touch();
        if self.format != Format::V2 {
            return Err("MIDI tracks need a v2 project".into());
        }
        let smf = Smf::read(bytes).map_err(|e| e.to_string())?;
        let mut data = self.data.clone();
        let mut names = vec![];
        for (i, track) in smf.tracks.iter().enumerate() {
            let mut name = format!("{prefix} {}", i + 1);
            if let Some(extra) = track
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                name = format!("{name} {extra}")
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect();
            }
            while name.len() > 64 {
                name.pop();
            }
            if data.range(&name).is_ok() || self.routing.bus(&name).is_some() {
                return Err("duplicate track name".into());
            }
            let mut notes = Vec::with_capacity(track.clip.notes.len());
            for n in &track.clip.notes {
                let start = smf.tick_to_sample(n.start_tick, RATE);
                let end = smf.tick_to_sample(n.start_tick + n.duration_ticks, RATE);
                let len = end.saturating_sub(start).max(1);
                if start.saturating_add(len) > MAX_FRAMES_ANY as u64 {
                    return Err("MIDI note beyond 10 minutes".into());
                }
                notes.push(Note {
                    tick: Time::from_samples(start as i64, RATE.into())
                        .map_err(|_| "invalid MIDI time")?
                        .0,
                    length: Time::from_samples(len as i64, RATE.into())
                        .map_err(|_| "invalid MIDI time")?
                        .0,
                    pitch: u64::from(n.pitch),
                    velocity: u64::from(n.velocity),
                });
            }
            data.midi.push(MidiTrack {
                name: name.clone(),
                strip: Strip::default(),
                notes,
            });
            names.push(name);
        }
        self.update(data)?;
        Ok(names)
    }

    /// Writes every MIDI track as a Type 1 Standard MIDI File, one `MTrk`
    /// per track named after it, on channel `index % 16`, at 120 BPM and
    /// 24000 ticks per quarter (one tick per sample), so
    /// [`Project::import_mid`] restores the notes exactly. Notes are written
    /// in start order.
    pub fn export_mid(&self) -> Result<Vec<u8>> {
        let mut tracks = vec![];
        for (i, m) in self.data.midi.iter().enumerate() {
            let mut clip = MidiClip::new(u32::from(SMF_EXPORT_DIVISION));
            for n in &m.notes {
                clip.add_note(MidiNote {
                    pitch: n.pitch as u8,
                    velocity: n.velocity as u8,
                    start_tick: sample(n.tick)? as u64,
                    duration_ticks: sample(n.length)? as u64,
                })
                .map_err(|e| e.to_string())?;
            }
            clip.notes.sort_by_key(|n| n.start_tick);
            tracks.push(SmfTrack {
                name: Some(m.name.clone()),
                channel: (i % 16) as u8,
                clip,
            });
        }
        Smf {
            format: SmfFormat::MultiTrack,
            ticks_per_quarter: SMF_EXPORT_DIVISION,
            tempo: vec![TempoChange {
                tick: 0,
                micros_per_quarter: SMF_EXPORT_TEMPO,
            }],
            tracks,
        }
        .write()
        .map_err(|e| e.to_string())
    }

    /// `(track, plugin id)` of every insert in processing order.
    pub fn inserts(&self) -> impl Iterator<Item = (&str, &str)> {
        self.data
            .inserts
            .iter()
            .map(|fx| (fx.track.as_str(), fx.id.as_str()))
    }
}
