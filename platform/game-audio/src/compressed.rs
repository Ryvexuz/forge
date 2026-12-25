//! Sounds kept small on disk: FLAC, Ogg Vorbis, Ogg Opus and MP3.
//!
//! The decoders are part of the program, so a game plays these on a computer that has nothing
//! installed. Symphonia reads the files and decodes FLAC, Vorbis and MP3; `rusty-opus` decodes
//! Opus.
//!
//! Frames are counted from the first one that is meant to be heard: what an encoder put before
//! and after the sound is left out, so loops have no gap.

use std::fs::File;
use std::io::Seek;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use rusty_opus::OpusDecoder;
use rusty_opus::multistream::{ChannelLayout, OpusMSDecoder};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_FLAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as ReadError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::Timestamp;

use crate::error::AudioError;
use crate::limits::AudioLimits;

/// The rate Opus is always decoded at.
const OPUS_RATE: i32 = 48_000;
/// The longest Opus packet, in frames of one channel (120 ms).
const OPUS_PACKET: usize = 5_760;

/// Where each speaker of a WAV file is found in the order Vorbis and Opus use, by the number of
/// channels less one.
const SPEAKERS: [&[usize]; 8] = [
    &[0],
    &[0, 1],
    &[0, 2, 1],
    &[0, 1, 2, 3],
    &[0, 2, 1, 3, 4],
    &[0, 2, 1, 5, 3, 4],
    &[0, 2, 1, 6, 5, 3, 4],
    &[0, 2, 1, 7, 5, 6, 3, 4],
];

enum Decoder {
    Plain(Box<dyn AudioDecoder>),
    /// One stream of one or two channels.
    Opus(Box<OpusDecoder>),
    /// Several of them together, for more speakers.
    Surround(Box<OpusMSDecoder>),
}

/// A compressed sound file being read.
pub(crate) struct CompressedReader {
    file: File,
    format: Box<dyn FormatReader>,
    track: u32,
    decoder: Decoder,
    /// Whether the file says how long it is in a way that can be relied on.
    exact: bool,
    sample_rate: u32,
    channels: u16,
    gain: f32,
    /// The file's own count at the first frame to be heard.
    origin: i64,
    /// The file's own count at its first packet.
    first: i64,
    /// How much earlier to begin decoding for a jump to come out right.
    lead: i64,
    length: Option<u64>,
    /// The next frame handed out.
    at: u64,
    /// Frames before this one are decoded but not handed out.
    from: u64,
    /// Whether nothing was handed out since the last jump.
    jumped: bool,
    /// Whether the last jump was to the end.
    ended: bool,
    block: Vec<f32>,
    speakers: Vec<f32>,
}

fn damaged(e: ReadError) -> AudioError {
    match e {
        ReadError::IoError(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            AudioError::DamagedFile("the sound file ends too early".into())
        }
        ReadError::IoError(e) => AudioError::Io(e.to_string()),
        ReadError::Unsupported(what) => AudioError::UnsupportedFormat(what.into()),
        ReadError::LimitError(what) => AudioError::LimitsExceeded(what.into()),
        ReadError::ResetRequired => AudioError::UnsupportedFormat(
            "several sounds one after another in the same file".into(),
        ),
        other => AudioError::DamagedFile(other.to_string()),
    }
}

/// The libraries give up with a panic on some damaged files. That is an error like the others here,
/// not the end of the thread all music is read on.
fn guarded<T>(work: impl FnOnce() -> Result<T, AudioError>) -> Result<T, AudioError> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        Err(AudioError::DamagedFile(
            "what the sound file says makes no sense".into(),
        ))
    })
}

/// Reads the head of a file from its beginning.
fn begin(file: &File) -> Result<Box<dyn FormatReader>, AudioError> {
    let gone = |e: std::io::Error| AudioError::Io(e.to_string());
    let mut file = file.try_clone().map_err(gone)?;
    file.rewind().map_err(gone)?;
    symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            MediaSourceStream::new(Box::new(file), Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(damaged)
}

fn refused(e: rusty_opus::Error) -> AudioError {
    AudioError::DamagedFile(e.to_string())
}

fn opus(channels: u16) -> Result<Decoder, AudioError> {
    let decoder = OpusDecoder::new(OPUS_RATE, usize::from(channels)).map_err(refused)?;
    Ok(Decoder::Opus(Box::new(decoder)))
}

fn surround(layout: ChannelLayout) -> Result<Decoder, AudioError> {
    let decoder = OpusMSDecoder::with_layout(OPUS_RATE, layout).map_err(refused)?;
    Ok(Decoder::Surround(Box::new(decoder)))
}

impl CompressedReader {
    pub(crate) fn open(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        guarded(|| Self::begin(path, limits))
    }

    fn begin(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        let file =
            File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
        let format = begin(&file)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| AudioError::DamagedFile("no sound in the file".into()))?;
        let kind = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| AudioError::DamagedFile("no sound in the file".into()))?;
        let sample_rate = kind
            .sample_rate
            .ok_or_else(|| AudioError::DamagedFile("no sample rate in the file".into()))?;
        let channels = kind.channels.as_ref().map_or(0, |c| c.count());
        let channels = u16::try_from(channels).unwrap_or(u16::MAX);
        limits.check_format(sample_rate, channels)?;

        let first = track.start_ts.get();
        let mut origin = first.max(0);
        let mut length = track.num_frames;
        let mut gain = 1.0;
        let lead;
        let decoder = match kind.codec {
            CODEC_ID_OPUS => {
                let head = kind
                    .extra_data
                    .as_deref()
                    .filter(|h| h.len() >= 19)
                    .ok_or_else(|| AudioError::DamagedFile("no Opus header".into()))?;
                // What the encoder needed to get going, counted with the rest here.
                let skip = u16::from_le_bytes([head[10], head[11]]);
                origin = first + i64::from(skip);
                length = length.map(|n| n.saturating_sub(u64::from(skip)));
                let level = i16::from_le_bytes([head[16], head[17]]);
                gain = 10.0_f32.powf(f32::from(level) / (20.0 * 256.0));
                // RFC 7845 asks for 80 ms, after which it sounds right. After 400 ms it is the
                // same as without the jump, so a loop cannot be heard.
                lead = 19_200;
                if head[18] == 0 {
                    opus(channels)?
                } else {
                    surround(ChannelLayout::from_opus_head(head).map_err(refused)?)?
                }
            }
            id @ (CODEC_ID_FLAC | CODEC_ID_VORBIS | CODEC_ID_MP3) => {
                lead = match id {
                    CODEC_ID_FLAC => 0,
                    // Half of the longest block there can be.
                    CODEC_ID_VORBIS => 4_096,
                    // A packet is mixed into the one before, and some of it can be kept in the
                    // nine before that.
                    _ => 11 * 1_152,
                };
                Decoder::Plain(
                    symphonia::default::get_codecs()
                        .make_audio_decoder(kind, &AudioDecoderOptions::default())
                        .map_err(damaged)?,
                )
            }
            other => {
                return Err(AudioError::UnsupportedFormat(format!(
                    "codec {other} is not one for games"
                )));
            }
        };
        let exact = kind.codec == CODEC_ID_FLAC;
        let track = track.id;
        Ok(Self {
            file,
            format,
            track,
            decoder,
            exact,
            sample_rate,
            channels,
            gain,
            origin,
            first,
            lead,
            length,
            at: 0,
            from: 0,
            jumped: true,
            ended: false,
            block: Vec::new(),
            speakers: Vec::new(),
        })
    }

    pub(crate) const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) const fn channels(&self) -> u16 {
        self.channels
    }

    /// The number of frames, when the file says so. MP3 files are sometimes wrong about it.
    pub(crate) const fn length(&self) -> Option<u64> {
        self.length
    }

    /// The next frame [`Self::read`] gives.
    pub(crate) const fn at(&self) -> u64 {
        self.at
    }

    /// Adds the next frames to `out`, as many as the file keeps together. 0 at the end.
    pub(crate) fn read(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        guarded(|| self.next(out))
    }

    fn next(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        let channels = usize::from(self.channels);
        if self.ended {
            return Ok(0);
        }
        loop {
            let Some(packet) = self.format.next_packet().map_err(damaged)? else {
                if self.exact && self.length.is_some_and(|n| self.at < n) && !self.jumped {
                    return Err(AudioError::DamagedFile(
                        "the sound file ends too early".into(),
                    ));
                }
                return Ok(0);
            };
            if packet.track_id != self.track {
                continue;
            }
            self.decode(&packet)?;
            let frames = self.block.len() / channels;
            let begins = packet
                .pts
                .get()
                .saturating_add(i64::try_from(packet.trim_start.get()).unwrap_or(i64::MAX))
                .saturating_sub(self.origin);
            let early = i64::try_from(self.from)
                .unwrap_or(i64::MAX)
                .saturating_sub(begins);
            let early = usize::try_from(early.max(0))
                .unwrap_or(usize::MAX)
                .min(frames);
            if early == frames {
                continue;
            }
            if self.jumped {
                self.at = self.from.max(u64::try_from(begins).unwrap_or(0));
                self.jumped = false;
            }
            let heard = &self.block[early * channels..];
            if heard.iter().any(|s| !s.is_finite()) {
                return Err(AudioError::DamagedFile("a sample is not a number".into()));
            }
            out.extend_from_slice(heard);
            self.at += (frames - early) as u64;
            return Ok(frames - early);
        }
    }

    /// Goes to a packet at or before `ts`, which is in the file's own count.
    fn go(&mut self, ts: i64) -> Result<(), AudioError> {
        // The reader of FLAC files keeps what it had read ahead when a jump ends exactly where a
        // packet begins, as at the start of the file, so it is made anew.
        if self.exact {
            self.format = begin(&self.file)?;
        }
        let to = SeekTo::Timestamp {
            ts: Timestamp::from(ts),
            track_id: self.track,
        };
        self.format
            .seek(SeekMode::Accurate, to)
            .map(|_| ())
            .map_err(damaged)
    }

    /// Decodes one packet into `block`, without what is to be left out of it.
    fn decode(&mut self, packet: &Packet) -> Result<(), AudioError> {
        let channels = usize::from(self.channels);
        let frames = match &mut self.decoder {
            Decoder::Plain(decoder) => {
                let sound = decoder.decode(packet).map_err(damaged)?;
                if sound.spec().rate() != self.sample_rate || sound.num_planes() != channels {
                    return Err(AudioError::UnsupportedFormat(
                        "the sound changes its rate or channels on the way".into(),
                    ));
                }
                sound.copy_to_vec_interleaved(&mut self.block);
                return Ok(());
            }
            Decoder::Opus(decoder) => {
                self.block.resize(OPUS_PACKET * channels, 0.0);
                decoder
                    .decode(&packet.data, OPUS_PACKET, &mut self.block)
                    .map_err(refused)?
            }
            Decoder::Surround(decoder) => {
                self.speakers.resize(OPUS_PACKET * channels, 0.0);
                let frames = decoder
                    .decode(&packet.data, OPUS_PACKET, &mut self.speakers)
                    .map_err(refused)?;
                let order = SPEAKERS
                    .get(channels - 1)
                    .ok_or_else(|| AudioError::UnsupportedFormat("too many speakers".into()))?;
                self.block.clear();
                for frame in self.speakers[..frames * channels].chunks_exact(channels) {
                    self.block.extend(order.iter().map(|&s| frame[s]));
                }
                frames
            }
        };
        let left_out = |n: u64| usize::try_from(n).unwrap_or(usize::MAX).min(frames);
        let end = frames - left_out(packet.trim_end.get());
        let start = left_out(packet.trim_start.get()).min(end);
        self.block.truncate(end * channels);
        self.block.drain(..start * channels);
        if self.gain != 1.0 {
            for s in &mut self.block {
                *s *= self.gain;
            }
        }
        Ok(())
    }

    /// Goes to a frame, so that the next [`Self::read`] begins there.
    pub(crate) fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        guarded(|| self.jump(frame))
    }

    fn jump(&mut self, frame: u64) -> Result<(), AudioError> {
        let frame = self.length.map_or(frame, |n| frame.min(n));
        self.ended = self.length == Some(frame);
        if !self.ended {
            let ts = i64::try_from(frame)
                .unwrap_or(i64::MAX)
                .saturating_add(self.origin)
                .saturating_sub(self.lead)
                .max(self.first);
            // Where the search cannot find its way, as in the last packets of some FLAC files, it
            // is the long way: decoding from the start.
            if self.go(ts).is_err() {
                self.go(self.first)?;
            }
        }
        match &mut self.decoder {
            Decoder::Plain(d) => d.reset(),
            Decoder::Opus(_) => self.decoder = opus(self.channels)?,
            Decoder::Surround(d) => {
                let layout = d.layout().clone();
                self.decoder = surround(layout)?;
            }
        }
        self.at = frame;
        self.from = frame;
        self.jumped = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const TUNES: [&str; 4] = ["tune.flac", "tune_vorbis.ogg", "tune_opus.ogg", "tune.mp3"];
    /// How long the tune was before it was compressed.
    const FRAMES: usize = 96_123;

    fn open(name: &str) -> CompressedReader {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        CompressedReader::open(&path, &AudioLimits::for_memory())
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn rest(reader: &mut CompressedReader, name: &str) -> Vec<f32> {
        let mut all = Vec::new();
        while reader
            .read(&mut all)
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            > 0
        {}
        all
    }

    /// How far the sound is above what differs, in decibels.
    fn clear(sound: &[f32], from: &[f32]) -> f64 {
        let power = |s: &mut dyn Iterator<Item = f32>| -> f64 { s.map(|x| f64::from(x * x)).sum() };
        let differs = power(&mut sound.iter().zip(from).map(|(a, b)| a - b));
        10.0 * (power(&mut from.iter().copied()) / differs.max(1e-30)).log10()
    }

    #[test]
    fn what_comes_out_is_as_long_as_what_went_in_and_in_its_place() {
        let tune = rest(&mut open("tune.flac"), "tune.flac");
        assert_eq!(tune.len(), FRAMES * 2);
        for name in &TUNES[1..] {
            let mut reader = open(name);
            assert_eq!(reader.length(), Some(FRAMES as u64), "{name}");
            let heard = rest(&mut reader, name);
            assert_eq!(heard.len(), FRAMES * 2, "{name}");
            assert_eq!(reader.at(), FRAMES as u64, "{name}");
            let here = clear(&heard, &tune);
            let late = clear(&heard[2..], &tune[..tune.len() - 2]);
            let soon = clear(&heard[..tune.len() - 2], &tune[2..]);
            assert!(
                here > 12.0 && here > late + 3.0 && here > soon + 3.0,
                "{name}: {here:.1} dB, one frame off {late:.1} and {soon:.1}"
            );
        }
    }

    #[test]
    fn a_jump_goes_on_as_if_everything_before_had_been_heard() {
        for name in TUNES {
            let mut reader = open(name);
            let all = rest(&mut reader, name);
            // Back to the start from the middle, after any number of packets.
            for packets in 1..12 {
                let mut heard = Vec::new();
                reader.seek(0).unwrap();
                for _ in 0..packets {
                    reader.read(&mut heard).unwrap();
                }
                assert!(
                    heard == all[..heard.len()],
                    "{name} after {packets} packets"
                );
            }
            for frame in [50_001, 0, 1, 700, 95_999, 12_345, 33_333, FRAMES] {
                reader
                    .seek(frame as u64)
                    .unwrap_or_else(|e| panic!("{name} to {frame}: {e}"));
                assert_eq!(reader.at(), frame as u64, "{name}");
                let heard = rest(&mut reader, name);
                let from = &all[frame * 2..];
                assert_eq!(heard.len(), from.len(), "{name} from {frame}");
                let worst = heard
                    .iter()
                    .zip(from)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0, f32::max);
                assert!(worst < 1e-5, "{name} from {frame}: {worst}");
            }
        }
    }

    /// The packets of noise are larger than the search expects at the end of a file.
    #[test]
    fn a_jump_into_the_last_packet_of_a_loud_file_arrives() {
        let mut reader = open("noise.flac");
        let all = rest(&mut reader, "noise.flac");
        for frame in (0..all.len() / 2).step_by(499) {
            reader.seek(frame as u64).unwrap();
            let heard = rest(&mut reader, "noise.flac");
            assert!(heard == all[frame * 2..], "from {frame}");
        }
    }

    #[test]
    fn six_speakers_come_in_the_order_of_wav_files() {
        const TONES: [f64; 6] = [300.0, 400.0, 500.0, 60.0, 700.0, 800.0];
        for name in ["six_vorbis.ogg", "six_opus.ogg"] {
            let mut reader = open(name);
            assert_eq!(reader.channels(), 6, "{name}");
            let all = rest(&mut reader, name);
            assert_eq!(all.len(), 24_000 * 6, "{name}");
            for (speaker, own) in TONES.iter().enumerate() {
                let loud = |tone: f64| {
                    let (mut re, mut im) = (0.0_f64, 0.0_f64);
                    // 0.4 s: a whole number of turns of every tone.
                    for (i, frame) in all
                        .as_chunks::<6>()
                        .0
                        .iter()
                        .skip(2_400)
                        .take(19_200)
                        .enumerate()
                    {
                        let turn = std::f64::consts::TAU * tone * i as f64 / 48_000.0;
                        re += f64::from(frame[speaker]) * turn.cos();
                        im += f64::from(frame[speaker]) * turn.sin();
                    }
                    2.0 * re.hypot(im) / 19_200.0
                };
                // libvorbis itself plays the bass of this file at 0.30.
                assert!((loud(*own) - 0.25).abs() < 0.06, "{name} {speaker}");
                for other in TONES.iter().filter(|t| *t != own) {
                    let there = loud(*other);
                    assert!(there < 0.02, "{name} {speaker} plays {other} Hz: {there}");
                }
            }
        }
    }
}
