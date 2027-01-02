//! Sounds kept small on disk: FLAC, Ogg Vorbis, Ogg Opus and MP3.
//!
//! The decoders are part of the program, so a game plays these on a computer that has nothing
//! installed. FLAC and Ogg Vorbis use the in-house readers. Symphonia still reads MP3, and still
//! demuxes Ogg Opus for `rusty-opus`. Symphonia also stays available as the comparison provider.
//!
//! Frames are counted from the first one that is meant to be heard: what an encoder put before
//! and after the sound is left out, so loops have no gap.

use std::fs::File;
use std::io::Seek;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(test)]
use std::path::Path;

use rusty_opus::OpusDecoder;
use rusty_opus::multistream::{ChannelLayout, OpusMSDecoder};
use symphonia::core::audio::conv::FromSample;
use symphonia::core::audio::sample::Sample;
use symphonia::core::audio::{Audio, AudioBuffer, GenericAudioBufferRef};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_FLAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as ReadError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use crate::decode::{AudioFileFormat, detect_format_magic};
use crate::error::AudioError;
use crate::limits::AudioLimits;
use crate::owned::flac::FlacReader;
use crate::owned::ogg::OggReader;
use crate::owned::vorbis::VorbisReader;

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
    inner: Inner,
}

enum Inner {
    Flac(FlacReader),
    Vorbis(VorbisReader),
    Provider(ProviderReader),
}

/// Symphonia-backed reader. MP3 and Ogg Opus still use this path. Tests open it
/// directly when they compare the in-house FLAC and Vorbis readers.
struct ProviderReader {
    /// Kept only for FLAC so `seek` can reopen a fresh `FormatReader` when needed.
    file: Option<File>,
    format: Box<dyn FormatReader>,
    track: u32,
    decoder: Decoder,
    /// Whether the file says how long it is in a way that can be relied on.
    exact: bool,
    /// Whether `format` has read or sought past its initial state.
    format_read: bool,
    /// Whether `decoder` has decoded any packet since creation or last reset.
    decoder_dirty: bool,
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
    /// Pre-allocated fixed-size scratch buffer for Opus/Surround decode (never truncated),
    /// or fallback staging buffer for exotic channel counts.
    scratch: Vec<f32>,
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

fn hint_for(fmt: Option<AudioFileFormat>) -> Hint {
    let mut hint = Hint::new();
    match fmt {
        Some(AudioFileFormat::Flac) => {
            hint.with_extension("flac");
        }
        Some(AudioFileFormat::Ogg) => {
            hint.with_extension("ogg");
        }
        Some(AudioFileFormat::Mp3) => {
            hint.with_extension("mp3");
        }
        Some(AudioFileFormat::Wav) | None => {}
    }
    hint
}

/// Reads the head of a file from its beginning, taking ownership of `file`.
fn begin_owned(
    mut file: File,
    fmt: Option<AudioFileFormat>,
) -> Result<Box<dyn FormatReader>, AudioError> {
    let gone = |e: std::io::Error| AudioError::Io(e.to_string());
    file.rewind().map_err(gone)?;
    let hint = hint_for(fmt);
    symphonia::default::get_probe()
        .probe(
            &hint,
            MediaSourceStream::new(Box::new(file), Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(damaged)
}

/// Clones `file` and reads its head from its beginning (used for FLAC seek resets).
fn begin_cloned(
    file: &File,
    fmt: Option<AudioFileFormat>,
) -> Result<Box<dyn FormatReader>, AudioError> {
    let gone = |e: std::io::Error| AudioError::Io(e.to_string());
    let cloned = file.try_clone().map_err(gone)?;
    begin_owned(cloned, fmt)
}

/// Interleaves frames `early..frames` of a planar integer `AudioBuffer` directly into `out`.
/// Integer samples converted to `f32` are always finite.
fn append_int_planar<S: Sample>(
    buf: &AudioBuffer<S>,
    early: usize,
    channels: usize,
    out: &mut Vec<f32>,
) where
    f32: FromSample<S>,
{
    let frames = buf.frames();
    let keep = frames - early;
    if keep == 0 {
        return;
    }
    out.reserve(keep * channels);
    match channels {
        1 => {
            let p0 = &buf.plane(0).unwrap()[early..frames];
            out.extend(p0.iter().map(|&s| f32::from_sample(s)));
        }
        2 => {
            let (p0, p1) = buf.plane_pair(0, 1).unwrap();
            for (&l, &r) in p0[early..frames].iter().zip(&p1[early..frames]) {
                out.push(f32::from_sample(l));
                out.push(f32::from_sample(r));
            }
        }
        _ => {
            for f in early..frames {
                for c in 0..channels {
                    out.push(f32::from_sample(buf.plane(c).unwrap()[f]));
                }
            }
        }
    }
}

/// Interleaves frames `early..frames` of a planar `f32` `AudioBuffer` directly into `out`,
/// rejecting any non-finite sample without leaving partial samples appended.
fn append_f32_planar(
    buf: &AudioBuffer<f32>,
    early: usize,
    channels: usize,
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    let frames = buf.frames();
    let keep = frames - early;
    if keep == 0 {
        return Ok(());
    }
    let old_len = out.len();
    out.reserve(keep * channels);
    match channels {
        1 => {
            let p0 = &buf.plane(0).unwrap()[early..frames];
            if p0.iter().any(|s| !s.is_finite()) {
                return Err(AudioError::DamagedFile("a sample is not a number".into()));
            }
            out.extend_from_slice(p0);
        }
        2 => {
            let (p0, p1) = buf.plane_pair(0, 1).unwrap();
            let s0 = &p0[early..frames];
            let s1 = &p1[early..frames];
            let mut bad = false;
            for (&l, &r) in s0.iter().zip(s1) {
                if !(l.is_finite() && r.is_finite()) {
                    bad = true;
                    break;
                }
                out.push(l);
                out.push(r);
            }
            if bad {
                out.truncate(old_len);
                return Err(AudioError::DamagedFile("a sample is not a number".into()));
            }
        }
        6 => {
            let p0 = &buf.plane(0).unwrap()[early..frames];
            let p1 = &buf.plane(1).unwrap()[early..frames];
            let p2 = &buf.plane(2).unwrap()[early..frames];
            let p3 = &buf.plane(3).unwrap()[early..frames];
            let p4 = &buf.plane(4).unwrap()[early..frames];
            let p5 = &buf.plane(5).unwrap()[early..frames];
            let mut bad = false;
            for i in 0..keep {
                let s = [p0[i], p1[i], p2[i], p3[i], p4[i], p5[i]];
                if !s.iter().all(|v| v.is_finite()) {
                    bad = true;
                    break;
                }
                out.extend_from_slice(&s);
            }
            if bad {
                out.truncate(old_len);
                return Err(AudioError::DamagedFile("a sample is not a number".into()));
            }
        }
        _ => {
            for f in early..frames {
                for c in 0..channels {
                    let v = buf.plane(c).unwrap()[f];
                    if !v.is_finite() {
                        out.truncate(old_len);
                        return Err(AudioError::DamagedFile("a sample is not a number".into()));
                    }
                    out.push(v);
                }
            }
        }
    }
    Ok(())
}

fn append_f64_planar(
    buf: &AudioBuffer<f64>,
    early: usize,
    channels: usize,
    out: &mut Vec<f32>,
) -> Result<(), AudioError> {
    let frames = buf.frames();
    let keep = frames - early;
    if keep == 0 {
        return Ok(());
    }
    let old_len = out.len();
    out.reserve(keep * channels);
    for f in early..frames {
        for c in 0..channels {
            let v = f32::from_sample(buf.plane(c).unwrap()[f]);
            if !v.is_finite() {
                out.truncate(old_len);
                return Err(AudioError::DamagedFile("a sample is not a number".into()));
            }
            out.push(v);
        }
    }
    Ok(())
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
    #[cfg(test)]
    pub(crate) fn open(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        guarded(|| {
            let file =
                File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
            Self::begin(file, None, limits)
        })
    }

    #[cfg(test)]
    pub(crate) fn open_provider(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        guarded(|| {
            let file =
                File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
            Ok(Self {
                inner: Inner::Provider(ProviderReader::begin(file, None, limits)?),
            })
        })
    }

    pub(crate) fn open_file(
        file: File,
        fmt: AudioFileFormat,
        limits: &AudioLimits,
    ) -> Result<Self, AudioError> {
        guarded(|| Self::begin(file, Some(fmt), limits))
    }

    fn begin(
        mut file: File,
        fmt: Option<AudioFileFormat>,
        limits: &AudioLimits,
    ) -> Result<Self, AudioError> {
        let fmt = match fmt {
            Some(fmt) => fmt,
            None => sniff_format(&mut file)?,
        };
        let inner = match fmt {
            AudioFileFormat::Flac => Inner::Flac(FlacReader::open(file, limits)?),
            AudioFileFormat::Ogg if ogg_is_vorbis(&file)? => {
                Inner::Vorbis(VorbisReader::open(file, limits)?)
            }
            AudioFileFormat::Ogg | AudioFileFormat::Mp3 => {
                Inner::Provider(ProviderReader::begin(file, Some(fmt), limits)?)
            }
            AudioFileFormat::Wav => {
                return Err(AudioError::UnsupportedFormat(
                    "WAV is decoded on its own path".into(),
                ));
            }
        };
        Ok(Self { inner })
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        match &self.inner {
            Inner::Flac(r) => r.sample_rate(),
            Inner::Vorbis(r) => r.sample_rate(),
            Inner::Provider(r) => r.sample_rate(),
        }
    }

    pub(crate) fn channels(&self) -> u16 {
        match &self.inner {
            Inner::Flac(r) => r.channels(),
            Inner::Vorbis(r) => r.channels(),
            Inner::Provider(r) => r.channels(),
        }
    }

    pub(crate) fn length(&self) -> Option<u64> {
        match &self.inner {
            Inner::Flac(r) => r.length(),
            Inner::Vorbis(r) => r.length(),
            Inner::Provider(r) => r.length(),
        }
    }

    pub(crate) fn at(&self) -> u64 {
        match &self.inner {
            Inner::Flac(r) => r.at(),
            Inner::Vorbis(r) => r.at(),
            Inner::Provider(r) => r.at(),
        }
    }

    pub(crate) fn read(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        guarded(|| match &mut self.inner {
            Inner::Flac(r) => r.read(out),
            Inner::Vorbis(r) => r.read(out),
            Inner::Provider(r) => r.read(out),
        })
    }

    pub(crate) fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        guarded(|| match &mut self.inner {
            Inner::Flac(r) => r.seek(frame),
            Inner::Vorbis(r) => r.seek(frame),
            Inner::Provider(r) => r.seek(frame),
        })
    }
}

fn sniff_format(file: &mut File) -> Result<AudioFileFormat, AudioError> {
    use std::io::{Read, Seek};
    file.rewind().map_err(|e| AudioError::Io(e.to_string()))?;
    let mut header = [0u8; 12];
    let n = file
        .read(&mut header)
        .map_err(|e| AudioError::Io(e.to_string()))?;
    file.rewind().map_err(|e| AudioError::Io(e.to_string()))?;
    detect_format_magic(&header[..n])
}

fn ogg_is_vorbis(file: &File) -> Result<bool, AudioError> {
    let cloned = file
        .try_clone()
        .map_err(|e| AudioError::Io(e.to_string()))?;
    let mut ogg = OggReader::open(cloned)?;
    let Some(packet) = ogg.next_packet()? else {
        return Err(AudioError::DamagedFile("Ogg file has no packets".into()));
    };
    Ok(packet.data.len() >= 7 && packet.data[0] == 1 && &packet.data[1..7] == b"vorbis")
}

impl ProviderReader {
    fn begin(
        file: File,
        fmt: Option<AudioFileFormat>,
        limits: &AudioLimits,
    ) -> Result<Self, AudioError> {
        // Only FLAC ever needs to recreate the FormatReader on seek.
        let backup = if matches!(fmt, None | Some(AudioFileFormat::Flac)) {
            Some(
                file.try_clone()
                    .map_err(|e| AudioError::Io(e.to_string()))?,
            )
        } else {
            None
        };
        let format = begin_owned(file, fmt)?;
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
        let mut scratch = Vec::new();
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
                // Allocate the Opus decode scratch once and never truncate it, avoiding
                // per-packet 46–138 KB zeroing.
                scratch = vec![0.0_f32; OPUS_PACKET * usize::from(channels)];
                if head[18] == 0 {
                    opus(channels)?
                } else {
                    let mut layout = ChannelLayout::from_opus_head(head).map_err(refused)?;
                    let order = SPEAKERS
                        .get(usize::from(channels) - 1)
                        .ok_or_else(|| AudioError::UnsupportedFormat("too many speakers".into()))?;
                    if layout.mapping.len() == order.len() {
                        // Remap output channel order once at open time so OpusMSDecoder writes
                        // directly in WAV speaker order with zero post-decode reordering.
                        layout.mapping = order.iter().map(|&s| layout.mapping[s]).collect();
                    }
                    surround(layout)?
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
            file: if exact { backup } else { None },
            format,
            track,
            decoder,
            exact,
            format_read: false,
            decoder_dirty: false,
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
            scratch,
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
            self.format_read = true;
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
            self.decoder_dirty = true;
            let begins = packet
                .pts
                .get()
                .saturating_add(i64::try_from(packet.trim_start.get()).unwrap_or(i64::MAX))
                .saturating_sub(self.origin);
            let early_raw = i64::try_from(self.from)
                .unwrap_or(i64::MAX)
                .saturating_sub(begins);

            match &mut self.decoder {
                Decoder::Plain(decoder) => {
                    let sound = decoder.decode(&packet).map_err(damaged)?;
                    if sound.spec().rate() != self.sample_rate || sound.num_planes() != channels {
                        return Err(AudioError::UnsupportedFormat(
                            "the sound changes its rate or channels on the way".into(),
                        ));
                    }
                    let frames = sound.frames();
                    let early = usize::try_from(early_raw.max(0))
                        .unwrap_or(usize::MAX)
                        .min(frames);
                    if early == frames {
                        continue;
                    }
                    match sound {
                        GenericAudioBufferRef::F32(buf) => {
                            append_f32_planar(buf, early, channels, out)?;
                        }
                        GenericAudioBufferRef::S16(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::S24(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::S32(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::S8(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::U8(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::U16(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::U24(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::U32(buf) => {
                            append_int_planar(buf, early, channels, out);
                        }
                        GenericAudioBufferRef::F64(buf) => {
                            append_f64_planar(buf, early, channels, out)?;
                        }
                    }
                    if self.jumped {
                        self.at = self.from.max(u64::try_from(begins).unwrap_or(0));
                        self.jumped = false;
                    }
                    self.at += (frames - early) as u64;
                    return Ok(frames - early);
                }
                Decoder::Opus(_) | Decoder::Surround(_) => {
                    let decoded_frames = match &mut self.decoder {
                        Decoder::Opus(decoder) => decoder
                            .decode(&packet.data, OPUS_PACKET, &mut self.scratch)
                            .map_err(refused)?,
                        Decoder::Surround(decoder) => decoder
                            .decode(&packet.data, OPUS_PACKET, &mut self.scratch)
                            .map_err(refused)?,
                        Decoder::Plain(_) => unreachable!(),
                    };
                    let left_out =
                        |n: u64| usize::try_from(n).unwrap_or(usize::MAX).min(decoded_frames);
                    let end = decoded_frames - left_out(packet.trim_end.get());
                    let start = left_out(packet.trim_start.get()).min(end);
                    let frames = end - start;
                    let early = usize::try_from(early_raw.max(0))
                        .unwrap_or(usize::MAX)
                        .min(frames);
                    if early == frames {
                        continue;
                    }
                    let heard = &self.scratch[(start + early) * channels..end * channels];
                    if heard.iter().any(|s| !s.is_finite()) {
                        return Err(AudioError::DamagedFile("a sample is not a number".into()));
                    }
                    if self.gain != 1.0 {
                        let g = self.gain;
                        out.reserve(heard.len());
                        out.extend(heard.iter().map(|&s| s * g));
                    } else {
                        out.extend_from_slice(heard);
                    }
                    if self.jumped {
                        self.at = self.from.max(u64::try_from(begins).unwrap_or(0));
                        self.jumped = false;
                    }
                    self.at += (frames - early) as u64;
                    return Ok(frames - early);
                }
            }
        }
    }

    /// Goes to a packet at or before `ts`, which is in the file's own count.
    fn go(&mut self, ts: i64) -> Result<(), AudioError> {
        // The reader of FLAC files keeps what it had read ahead when a jump ends exactly where a
        // packet begins, as at the start of the file, so it is made anew once it has read.
        if self.exact
            && self.format_read
            && let Some(ref file) = self.file
        {
            self.format = begin_cloned(file, Some(AudioFileFormat::Flac))?;
        }
        self.format_read = true;
        let to = SeekTo::Timestamp {
            ts: Timestamp::from(ts),
            track_id: self.track,
        };
        self.format
            .seek(SeekMode::Accurate, to)
            .map(|_| ())
            .map_err(damaged)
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
        if self.decoder_dirty {
            match &mut self.decoder {
                Decoder::Plain(d) => d.reset(),
                Decoder::Opus(_) => self.decoder = opus(self.channels)?,
                Decoder::Surround(d) => {
                    let layout = d.layout().clone();
                    self.decoder = surround(layout)?;
                }
            }
            self.decoder_dirty = false;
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
