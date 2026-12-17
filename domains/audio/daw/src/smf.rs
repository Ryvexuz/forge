//! Standard MIDI File (`.mid`, SMF) Type 0 and Type 1 reader and writer.
//!
//! Pure Rust and allocation-bounded. Reading decodes variable-length
//! quantities, running status, tempo meta-events (`FF 51 03`), track names
//! (`FF 03`) and note-on/note-off pairs into one [`MidiClip`] per (track,
//! channel), plus a tempo map. Everything else (controllers, program changes,
//! pitch bend, SysEx, other meta-events and unknown chunks) is skipped and
//! counted in [`SmfReport`].
//!
//! Pairing is first-in, first-out per channel and pitch, and note-on with
//! velocity 0 is a note-off. The writer emits, at equal ticks, tempo changes
//! first, then note-offs, then note-ons, and uses running status with
//! velocity-0 note-ons for note-offs. So [`Smf::read`] of [`Smf::write`]
//! reproduces every note exactly, with one inherent SMF limit: two notes of
//! the same channel and pitch where the later one ends first (nested) come
//! back FIFO-paired, as in every SMF reader. Note-off velocities are not kept.
//!
//! Limits: [`MAX_SMF_BYTES`], [`MAX_SMF_TRACKS`] chunks, [`MAX_SMF_EVENTS`]
//! events per file, 4-byte VLQs, and no SMPTE time division or Type 2 files.
//! Malformed, truncated and oversized input returns an [`SmfError`], never a
//! panic.

use crate::midi::{MidiClip, MidiNote};
use std::fmt;

/// Largest accepted `.mid` file.
pub const MAX_SMF_BYTES: usize = 16 * 1024 * 1024;
/// Most `MTrk` chunks in one file.
pub const MAX_SMF_TRACKS: usize = 256;
/// Most events (all kinds) in one file.
pub const MAX_SMF_EVENTS: usize = 1 << 20;
/// SMF default tempo (120 BPM) before the first tempo event.
pub const DEFAULT_MICROS_PER_QUARTER: u32 = 500_000;
/// Largest value a 4-byte variable-length quantity holds.
const MAX_VLQ: u32 = 0x0FFF_FFFF;

/// SMF file type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmfFormat {
    /// Type 0: one `MTrk` holding every channel.
    Single,
    /// Type 1: simultaneous tracks; the writer puts the tempo map in a
    /// first conductor track.
    MultiTrack,
}

/// A tempo change at an absolute tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TempoChange {
    pub tick: u64,
    /// Microseconds per quarter note, `1..=0xFF_FFFF`.
    pub micros_per_quarter: u32,
}

/// Notes of one channel of one `MTrk`, in note-on order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmfTrack {
    /// First `FF 03` track name of the chunk, if any (lossy UTF-8).
    pub name: Option<String>,
    /// MIDI channel `0..=15`.
    pub channel: u8,
    /// Notes in SMF ticks. `ticks_per_beat` equals [`Smf::ticks_per_quarter`].
    pub clip: MidiClip,
}

/// A decoded Standard MIDI File.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Smf {
    pub format: SmfFormat,
    /// Metrical time division, `1..=0x7FFF` ticks per quarter note.
    pub ticks_per_quarter: u16,
    /// Tempo changes ordered by tick. Empty means 120 BPM throughout.
    pub tempo: Vec<TempoChange>,
    /// Tracks holding notes. Chunks without notes (such as a conductor
    /// track) contribute only tempo.
    pub tracks: Vec<SmfTrack>,
}

/// What [`Smf::read_with_report`] skipped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmfReport {
    /// Events that are not notes, tempo or track names.
    pub ignored_events: usize,
    /// Note-offs without a sounding note.
    pub stray_note_offs: usize,
    /// Notes with zero length, which a [`MidiClip`] cannot hold.
    pub zero_length_notes: usize,
    /// Notes still sounding at end of track, closed there.
    pub unterminated_notes: usize,
    /// Non-`MTrk` chunks.
    pub unknown_chunks: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmfError {
    /// Input ends inside a chunk, event or quantity.
    Truncated(&'static str),
    /// Invalid `MThd` or chunk layout.
    BadHeader(&'static str),
    /// Valid SMF outside this implementation (SMPTE time, Type 2).
    Unsupported(&'static str),
    /// A size, count or time limit was exceeded.
    TooLarge(&'static str),
    /// An invalid event.
    Malformed(&'static str),
    /// A value that cannot be written.
    Invalid(&'static str),
}

impl fmt::Display for SmfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(m) => write!(f, "truncated MIDI file: {m}"),
            Self::BadHeader(m) => write!(f, "invalid MIDI file header: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported MIDI file: {m}"),
            Self::TooLarge(m) => write!(f, "MIDI file too large: {m}"),
            Self::Malformed(m) => write!(f, "malformed MIDI event: {m}"),
            Self::Invalid(m) => write!(f, "cannot write MIDI file: {m}"),
        }
    }
}

impl std::error::Error for SmfError {}

type Result<T> = std::result::Result<T, SmfError>;

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn byte(&mut self, what: &'static str) -> Result<u8> {
        let b = *self.data.get(self.pos).ok_or(SmfError::Truncated(what))?;
        self.pos += 1;
        Ok(b)
    }
    fn take(&mut self, len: usize, what: &'static str) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.data.len())
            .ok_or(SmfError::Truncated(what))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u16(&mut self, what: &'static str) -> Result<u16> {
        let b = self.take(2, what)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self, what: &'static str) -> Result<u32> {
        let b = self.take(4, what)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// A variable-length quantity of at most four bytes.
    fn vlq(&mut self) -> Result<u32> {
        let mut v = 0_u32;
        for _ in 0..4 {
            let b = self.byte("variable-length quantity")?;
            v = (v << 7) | u32::from(b & 0x7F);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(SmfError::Malformed(
            "variable-length quantity longer than 4 bytes",
        ))
    }
    fn done(&self) -> bool {
        self.pos >= self.data.len()
    }
}

/// Writes `v` (at most [`MAX_VLQ`]) as a variable-length quantity.
fn put_vlq(out: &mut Vec<u8>, v: u32) {
    debug_assert!(v <= MAX_VLQ);
    let mut groups = [0_u8; 4];
    let mut n = 0;
    let mut rest = v;
    loop {
        groups[n] = (rest & 0x7F) as u8;
        n += 1;
        rest >>= 7;
        if rest == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(groups[i] | if i > 0 { 0x80 } else { 0 });
    }
}

/// A note in flight: start tick and its index in the channel list.
type Open = (u64, usize);

/// Sets the length of an open note that ends at `end`.
fn close(notes: &mut [MidiNote], (start, idx): Open, end: u64) {
    notes[idx].duration_ticks = end - start;
}

struct TrackRead {
    name: Option<String>,
    /// Per channel, notes with their final lengths (zero-length ones pruned).
    notes: Vec<Vec<MidiNote>>,
}

fn read_track(
    body: &[u8],
    tempo: &mut Vec<TempoChange>,
    events: &mut usize,
    report: &mut SmfReport,
) -> Result<TrackRead> {
    let mut c = Cursor { data: body, pos: 0 };
    let mut tick = 0_u64;
    let mut running: Option<u8> = None;
    let mut name = None;
    let mut notes: Vec<Vec<MidiNote>> = vec![Vec::new(); 16];
    // Sounding notes per channel * 128 + pitch, oldest first.
    let mut open: Vec<std::collections::VecDeque<Open>> = vec![Default::default(); 16 * 128];
    loop {
        if c.done() {
            return Err(SmfError::Truncated("track without end-of-track event"));
        }
        *events += 1;
        if *events > MAX_SMF_EVENTS {
            return Err(SmfError::TooLarge("event count"));
        }
        tick = tick
            .checked_add(u64::from(c.vlq()?))
            .ok_or(SmfError::TooLarge("track time"))?;
        let first = c.byte("event status")?;
        let status = if first & 0x80 != 0 {
            first
        } else {
            c.pos -= 1;
            running.ok_or(SmfError::Malformed(
                "running status without a prior channel status",
            ))?
        };
        match status {
            0x80..=0xEF => {
                running = Some(status);
                let kind = status & 0xF0;
                let ch = usize::from(status & 0x0F);
                let a = c.byte("channel event data")?;
                let b = if kind == 0xC0 || kind == 0xD0 {
                    0
                } else {
                    c.byte("channel event data")?
                };
                if a & 0x80 != 0 || b & 0x80 != 0 {
                    return Err(SmfError::Malformed("status byte inside channel event data"));
                }
                let key = ch * 128 + usize::from(a);
                match (kind, b) {
                    (0x90, 1..) => {
                        notes[ch].push(MidiNote {
                            pitch: a,
                            velocity: b,
                            start_tick: tick,
                            duration_ticks: 0,
                        });
                        open[key].push_back((tick, notes[ch].len() - 1));
                    }
                    (0x80, _) | (0x90, 0) => match open[key].pop_front() {
                        Some(n) => close(&mut notes[ch], n, tick),
                        None => report.stray_note_offs += 1,
                    },
                    _ => report.ignored_events += 1,
                }
            }
            0xF0 | 0xF7 => {
                running = None;
                let len = c.vlq()? as usize;
                c.take(len, "SysEx data")?;
                report.ignored_events += 1;
            }
            0xFF => {
                running = None;
                let kind = c.byte("meta-event type")?;
                let len = c.vlq()? as usize;
                let data = c.take(len, "meta-event data")?;
                match kind {
                    0x2F => {
                        if len != 0 {
                            return Err(SmfError::Malformed("end-of-track with data"));
                        }
                        if !c.done() {
                            return Err(SmfError::Malformed("events after end of track"));
                        }
                        break;
                    }
                    0x51 => {
                        if len != 3 {
                            return Err(SmfError::Malformed("tempo event length is not 3"));
                        }
                        let us = u32::from_be_bytes([0, data[0], data[1], data[2]]);
                        if us == 0 {
                            return Err(SmfError::Malformed("zero tempo"));
                        }
                        tempo.push(TempoChange {
                            tick,
                            micros_per_quarter: us,
                        });
                    }
                    0x03 if name.is_none() => {
                        name = Some(String::from_utf8_lossy(data).into_owned());
                    }
                    _ => report.ignored_events += 1,
                }
            }
            _ => return Err(SmfError::Malformed("system message inside a track")),
        }
    }
    for (key, queue) in open.iter_mut().enumerate() {
        while let Some(n) = queue.pop_front() {
            report.unterminated_notes += 1;
            close(&mut notes[key / 128], n, tick);
        }
    }
    for list in &mut notes {
        let before = list.len();
        list.retain(|n| n.duration_ticks > 0);
        report.zero_length_notes += before - list.len();
    }
    Ok(TrackRead { name, notes })
}

/// One event of a track being written. Sorting by `(tick, kind, seq)` puts
/// names and tempo before note-offs before note-ons at the same tick.
struct Out {
    tick: u64,
    kind: u8,
    seq: usize,
    status: u8,
    data: Vec<u8>,
}

fn write_track(out: &mut Vec<u8>, mut events: Vec<Out>) -> Result<()> {
    events.sort_by_key(|e| (e.tick, e.kind, e.seq));
    let mut body = Vec::new();
    let mut tick = 0_u64;
    let mut running = None;
    for e in &events {
        let delta = u32::try_from(e.tick - tick)
            .ok()
            .filter(|&d| d <= MAX_VLQ)
            .ok_or(SmfError::TooLarge(
                "gap between events exceeds a 4-byte delta",
            ))?;
        put_vlq(&mut body, delta);
        tick = e.tick;
        if e.status == 0xFF {
            running = None;
            body.push(0xFF);
        } else if running != Some(e.status) {
            running = Some(e.status);
            body.push(e.status);
        }
        body.extend_from_slice(&e.data);
    }
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let len = u32::try_from(body.len()).map_err(|_| SmfError::TooLarge("track chunk"))?;
    out.extend_from_slice(b"MTrk");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(())
}

fn meta(tick: u64, kind: u8, payload: &[u8]) -> Out {
    let mut data = vec![kind];
    put_vlq(&mut data, payload.len() as u32);
    data.extend_from_slice(payload);
    Out {
        tick,
        kind: 0,
        seq: 0,
        status: 0xFF,
        data,
    }
}

fn tempo_events(tempo: &[TempoChange]) -> Vec<Out> {
    tempo
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut e = meta(t.tick, 0x51, &t.micros_per_quarter.to_be_bytes()[1..]);
            e.seq = i + 1;
            e
        })
        .collect()
}

fn note_events(tracks: &[&SmfTrack], events: &mut Vec<Out>) {
    let mut seq = 0;
    for t in tracks {
        let status = 0x90 | t.channel;
        for n in &t.clip.notes {
            seq += 1;
            events.push(Out {
                tick: n.start_tick + n.duration_ticks,
                kind: 1,
                seq,
                status,
                data: vec![n.pitch, 0],
            });
            events.push(Out {
                tick: n.start_tick,
                kind: 2,
                seq,
                status,
                data: vec![n.pitch, n.velocity],
            });
        }
    }
}

impl Smf {
    /// Decodes a Type 0 or Type 1 file.
    pub fn read(bytes: &[u8]) -> Result<Self> {
        Self::read_with_report(bytes).map(|(smf, _)| smf)
    }

    /// Decodes a Type 0 or Type 1 file and reports what was skipped.
    pub fn read_with_report(bytes: &[u8]) -> Result<(Self, SmfReport)> {
        if bytes.len() > MAX_SMF_BYTES {
            return Err(SmfError::TooLarge("file size"));
        }
        let mut c = Cursor {
            data: bytes,
            pos: 0,
        };
        if c.take(4, "MThd chunk id")? != b"MThd" {
            return Err(SmfError::BadHeader("missing MThd chunk"));
        }
        let header_len = c.u32("MThd length")? as usize;
        if header_len < 6 {
            return Err(SmfError::BadHeader("MThd shorter than 6 bytes"));
        }
        let mut h = Cursor {
            data: c.take(header_len, "MThd body")?,
            pos: 0,
        };
        let format = h.u16("format")?;
        let ntrks = usize::from(h.u16("track count")?);
        let division = h.u16("division")?;
        let format = match format {
            0 => SmfFormat::Single,
            1 => SmfFormat::MultiTrack,
            2 => return Err(SmfError::Unsupported("Type 2 (sequential tracks)")),
            _ => return Err(SmfError::BadHeader("unknown format")),
        };
        if division & 0x8000 != 0 {
            return Err(SmfError::Unsupported("SMPTE time division"));
        }
        if division == 0 {
            return Err(SmfError::BadHeader("zero ticks per quarter note"));
        }
        if ntrks == 0 || (format == SmfFormat::Single && ntrks != 1) {
            return Err(SmfError::BadHeader("track count does not match the format"));
        }
        if ntrks > MAX_SMF_TRACKS {
            return Err(SmfError::TooLarge("track count"));
        }
        let mut report = SmfReport::default();
        let mut tempo = Vec::new();
        let mut events = 0;
        let mut tracks = Vec::new();
        let mut found = 0;
        while !c.done() {
            let id = c.take(4, "chunk id")?;
            let len = c.u32("chunk length")? as usize;
            let body = c.take(len, "chunk body")?;
            if id != b"MTrk" {
                report.unknown_chunks += 1;
                continue;
            }
            found += 1;
            if found > ntrks {
                return Err(SmfError::BadHeader(
                    "more MTrk chunks than the header declares",
                ));
            }
            let read = read_track(body, &mut tempo, &mut events, &mut report)?;
            for (channel, notes) in read.notes.into_iter().enumerate() {
                if !notes.is_empty() {
                    tracks.push(SmfTrack {
                        name: read.name.clone(),
                        channel: channel as u8,
                        clip: MidiClip {
                            ticks_per_beat: u32::from(division),
                            notes,
                        },
                    });
                }
            }
        }
        if found < ntrks {
            return Err(SmfError::Truncated(
                "fewer MTrk chunks than the header declares",
            ));
        }
        tempo.sort_by_key(|t| t.tick);
        Ok((
            Self {
                format,
                ticks_per_quarter: division,
                tempo,
                tracks,
            },
            report,
        ))
    }

    /// Encodes the file. Type 1 writes a conductor track with the tempo map
    /// and then one `MTrk` per track; Type 0 merges everything into one
    /// `MTrk`, named only when every track shares one name.
    pub fn write(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend_from_slice(b"MThd");
        out.extend_from_slice(&6_u32.to_be_bytes());
        let (format, ntrks) = match self.format {
            SmfFormat::Single => (0_u16, 1_u16),
            SmfFormat::MultiTrack => (1, self.tracks.len() as u16 + 1),
        };
        out.extend_from_slice(&format.to_be_bytes());
        out.extend_from_slice(&ntrks.to_be_bytes());
        out.extend_from_slice(&self.ticks_per_quarter.to_be_bytes());
        match self.format {
            SmfFormat::Single => {
                let mut events = tempo_events(&self.tempo);
                let name = self.tracks.first().and_then(|t| t.name.as_deref());
                if let Some(name) = name
                    && self.tracks.iter().all(|t| t.name.as_deref() == Some(name))
                {
                    events.push(meta(0, 0x03, name.as_bytes()));
                }
                note_events(&self.tracks.iter().collect::<Vec<_>>(), &mut events);
                write_track(&mut out, events)?;
            }
            SmfFormat::MultiTrack => {
                write_track(&mut out, tempo_events(&self.tempo))?;
                for t in &self.tracks {
                    let mut events = Vec::new();
                    if let Some(name) = &t.name {
                        events.push(meta(0, 0x03, name.as_bytes()));
                    }
                    note_events(&[t], &mut events);
                    write_track(&mut out, events)?;
                }
            }
        }
        if out.len() > MAX_SMF_BYTES {
            return Err(SmfError::TooLarge("file size"));
        }
        Ok(out)
    }

    fn validate(&self) -> Result<()> {
        if self.ticks_per_quarter == 0 || self.ticks_per_quarter & 0x8000 != 0 {
            return Err(SmfError::Invalid("ticks per quarter must be 1..=32767"));
        }
        if self.tracks.len() >= MAX_SMF_TRACKS {
            return Err(SmfError::TooLarge("track count"));
        }
        let mut events = self.tempo.len();
        for t in &self.tempo {
            if !(1..=0xFF_FFFF).contains(&t.micros_per_quarter) {
                return Err(SmfError::Invalid("tempo must be 1..=0xFFFFFF microseconds"));
            }
        }
        for t in &self.tracks {
            if t.channel > 15 {
                return Err(SmfError::Invalid("channel must be 0..=15"));
            }
            if t.clip.ticks_per_beat != u32::from(self.ticks_per_quarter) {
                return Err(SmfError::Invalid(
                    "clip ticks per beat differ from the file division",
                ));
            }
            if t.name.as_ref().is_some_and(|n| n.len() > MAX_VLQ as usize) {
                return Err(SmfError::TooLarge("track name"));
            }
            events += 2 * t.clip.notes.len();
            for n in &t.clip.notes {
                if n.pitch > 127
                    || !(1..=127).contains(&n.velocity)
                    || n.duration_ticks == 0
                    || n.start_tick.checked_add(n.duration_ticks).is_none()
                {
                    return Err(SmfError::Invalid(
                        "note pitch, velocity or length out of range",
                    ));
                }
            }
        }
        if events > MAX_SMF_EVENTS {
            return Err(SmfError::TooLarge("event count"));
        }
        Ok(())
    }

    /// Microseconds per quarter note in force at `tick`.
    #[must_use]
    pub fn tempo_at(&self, tick: u64) -> u32 {
        self.tempo
            .iter()
            .take_while(|t| t.tick <= tick)
            .last()
            .map_or(DEFAULT_MICROS_PER_QUARTER, |t| t.micros_per_quarter)
    }

    /// Exact `tick * tempo_us * rate / (division * 10^6)` summed over tempo
    /// segments, as a fraction `(numerator, denominator)`.
    fn time_fraction(&self, tick: u64, scale: u128) -> (u128, u128) {
        let mut num = 0_u128;
        let mut at = 0_u64;
        let mut us = DEFAULT_MICROS_PER_QUARTER;
        for t in self.tempo.iter().take_while(|t| t.tick < tick) {
            num += u128::from(t.tick - at) * u128::from(us) * scale;
            at = t.tick;
            us = t.micros_per_quarter;
        }
        num += u128::from(tick - at) * u128::from(us) * scale;
        (num, u128::from(self.ticks_per_quarter) * 1_000_000)
    }

    /// Seconds from the start of the file to `tick`, through the tempo map.
    #[must_use]
    pub fn tick_to_seconds(&self, tick: u64) -> f64 {
        let (num, den) = self.time_fraction(tick, 1);
        num as f64 / den as f64
    }

    /// Nearest sample frame at `sample_rate` for `tick`, computed exactly in
    /// integers through the tempo map (halves round up).
    #[must_use]
    pub fn tick_to_sample(&self, tick: u64, sample_rate: u32) -> u64 {
        let (num, den) = self.time_fraction(tick, u128::from(sample_rate));
        u64::try_from((num + den / 2) / den).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vlq_matches_the_specification_examples() {
        for (v, bytes) in [
            (0x00_u32, &[0x00_u8][..]),
            (0x7F, &[0x7F]),
            (0x80, &[0x81, 0x00]),
            (0x2000, &[0xC0, 0x00]),
            (0x3FFF, &[0xFF, 0x7F]),
            (0x4000, &[0x81, 0x80, 0x00]),
            (0x0FFF_FFFF, &[0xFF, 0xFF, 0xFF, 0x7F]),
        ] {
            let mut out = vec![];
            put_vlq(&mut out, v);
            assert_eq!(out, bytes);
            assert_eq!(
                Cursor {
                    data: bytes,
                    pos: 0
                }
                .vlq(),
                Ok(v)
            );
        }
        let five = [0xFF, 0xFF, 0xFF, 0xFF, 0x7F];
        assert!(matches!(
            Cursor {
                data: &five,
                pos: 0
            }
            .vlq(),
            Err(SmfError::Malformed(_))
        ));
    }
}
