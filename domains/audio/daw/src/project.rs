//! Offline stereo takes. All public times are absolute timeline ticks except
//! the clip length and the source offset passed to `place`.
mod insert;
mod render;
mod storage;

use crate::{AutomationLane, DawSession, decode_pcm16_wav};
use timeline::time::Time;

const RATE: u32 = 48000;
const MAX_FRAMES: usize = 30 * RATE as usize;
const MAX_TRACKS: usize = 16;
const MAX_TOTAL: usize = 8_000_000;
const MAX_EVENTS: usize = 256;
type Result<T> = std::result::Result<T, String>;
type Frame = [i16; 2];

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

/// An embedded 48 kHz PCM16 project. Loading never opens a plugin or a source file.
pub struct Project {
    data: Arrangement,
    audio: Vec<Vec<Frame>>,
    state: Vec<u8>,
}

/// Stereo PCM16 WAVs. Stems follow insertion order and precede the master controls.
pub struct Bounce {
    pub master: Vec<u8>,
    pub stems: Vec<(String, Vec<u8>)>,
}

fn sample(tick: i64) -> Result<usize> {
    let at = Time(tick);
    let frames = at.to_samples(RATE.into()).map_err(|_| "invalid time")?;
    if frames < 0 || frames > MAX_FRAMES as i64 || Time::from_samples(frames, RATE.into()) != Ok(at)
    {
        return Err("time must be a whole sample in the first 30 seconds".into());
    }
    Ok(frames as usize)
}
fn ticks(frames: usize) -> Result<i64> {
    if frames > MAX_FRAMES {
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
impl Arrangement {
    fn index(&self, name: &str) -> Result<usize> {
        self.takes
            .iter()
            .position(|t| t.name == name)
            .ok_or_else(|| "unknown take".into())
    }
    fn validate(&self) -> Result<()> {
        let n = sample(self.duration)?;
        if n == 0
            || !(0.0..=4.0).contains(&self.master_gain)
            || self.takes.len() > MAX_TRACKS
            || n * self.takes.len() > MAX_TOTAL
        {
            return Err("invalid duration, master gain or project size".into());
        }
        let mut total = 0;
        for (i, t) in self.takes.iter().enumerate() {
            let len = sample(t.length)?;
            if t.name.trim().is_empty()
                || t.name.len() > 64
                || t.name.chars().any(char::is_control)
                || self.index(&t.name)? != i
                || t.frames > MAX_FRAMES as u64
                || len == 0
                || sample(t.start)? + len > n
                || sample(t.source_in)? + len > t.frames as usize
            {
                return Err("invalid or duplicate take, placement or trim".into());
            }
            total += t.frames as usize;
            if total > MAX_TOTAL {
                return Err("too much source audio".into());
            }
            let s = &t.strip;
            if !(-1.0..=1.0).contains(&s.pan)
                || !(0.0..=0.85).contains(&s.feedback)
                || s.delay_samples >= n as u64
                || (s.delay_samples == 0 && (!s.send.is_empty() || s.feedback != 0.))
            {
                return Err("invalid pan, delay or feedback".into());
            }
            lane(&s.gain, n, 1.)?;
            lane(&s.send, n, 0.)?;
        }
        if let Some(fx) = &self.insert {
            fx.validate(&self.takes[self.index(&fx.track)?])?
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
    /// Strip settings in stem order. Use `set_strip` to validate any edits.
    pub fn strips(&self) -> impl Iterator<Item = (&str, &Strip)> {
        self.data.takes.iter().map(|take| (take.name.as_str(), &take.strip))
    }

    pub fn duration(&self) -> Time {
        Time(self.data.duration)
    }

    pub fn has_insert(&self) -> bool {
        self.data.insert.is_some()
    }

    pub fn new(duration: Time) -> Result<Self> {
        let data = Arrangement {
            duration: duration.0,
            master_gain: 1.,
            master_mute: false,
            takes: vec![],
            insert: None,
        };
        data.validate()?;
        Ok(Self {
            data,
            audio: vec![],
            state: vec![],
        })
    }
    fn edited(&self, name: &str) -> Result<(Arrangement, usize)> {
        Ok((self.data.clone(), self.data.index(name)?))
    }
    fn update(&mut self, data: Arrangement) -> Result<()> {
        data.validate()?;
        self.data = data;
        Ok(())
    }
    fn added(&self, name: &str, start: Time, frames: usize) -> Result<Arrangement> {
        let mut data = self.data.clone();
        data.takes.push(Take {
            name: name.into(),
            start: start.0,
            source_in: 0,
            length: ticks(frames)?,
            frames: frames as u64,
            strip: Strip::default(),
        });
        data.validate()?;
        Ok(data)
    }
    /// Record caller-supplied input frames through an armed DAW track.
    pub fn record(&mut self, name: &str, start: Time, src: &[Frame]) -> Result<()> {
        let data = self.added(name, start, src.len())?;
        let mut pcm = vec![];
        capture(&mut pcm, 0, src)?;
        self.audio.push(pcm);
        self.data = data;
        Ok(())
    }
    pub fn import(&mut self, name: &str, start: Time, wav: &[u8]) -> Result<()> {
        if wav.len() > 4 * MAX_FRAMES + 65536 {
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
        let (mut data, i) = self.edited(name)?;
        let t = &mut data.takes[i];
        t.start = start.0;
        t.source_in = source_in.0;
        t.length = length.0;
        self.update(data)
    }
    /// Replace only the visible interval, retaining both trimmed handles.
    pub fn punch(&mut self, name: &str, at: Time, src: &[Frame]) -> Result<()> {
        let i = self.data.index(name)?;
        let t = &self.data.takes[i];
        let offset = sample(at.0)?
            .checked_sub(sample(t.start)?)
            .ok_or("punch before take")?;
        if src.is_empty() || src.len() > MAX_FRAMES || offset + src.len() > sample(t.length)? {
            return Err("outside take".into());
        }
        capture(&mut self.audio[i], sample(t.source_in)? + offset, src)
    }
    pub fn set_strip(&mut self, name: &str, strip: Strip) -> Result<()> {
        let (mut data, i) = self.edited(name)?;
        data.takes[i].strip = strip;
        self.update(data)
    }
    pub fn set_master(&mut self, gain: f64, mute: bool) -> Result<()> {
        let mut data = self.data.clone();
        data.master_gain = gain;
        data.master_mute = mute;
        self.update(data)
    }
}
