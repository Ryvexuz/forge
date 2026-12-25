//! Shared, tested codec pipeline composing [`Demuxer`] + automatic [`BitstreamFilter`]s +
//! [`CodecRegistry`] decoders/encoders + [`Muxer`] (CODEC-design.md §2.1).
//!
//! - [`VideoStreamReader`] decodes one video track into a reusable [`VideoFrame`], applying
//!   `h264_mp4toannexb` / `hevc_mp4toannexb` automatically for MP4/MOV tracks, flushing the
//!   decoder at end of stream so every frame comes out with its exact PTS, and supporting
//!   keyframe or frame-exact seeking.
//! - [`AudioStreamReader`] does the same for one audio track (`aac_adtstoasc` for raw ADTS AAC)
//!   with sample-exact seeking.
//! - [`MediaStreamWriter`] encodes video frames and/or audio buffers through the registry and
//!   muxes them into one container.
//!
//! Backends are chosen by the registry's hardware-first order when a reader opens. Seeking
//! re-opens the decoder on the same backend, so [`VideoStreamReader::backend`] never changes
//! mid-stream and no backend has to implement its own reset.

use std::path::{Path, PathBuf};

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::codec::{
    AudioDecoder, AudioEncoder, AudioStreamConfig, CodecBackendId, CodecError, CodecPolicy,
    CodecRegistry, EncodedPacket, Rational, VideoDecoder, VideoEncoder, VideoStreamConfig,
};
use crate::container::{Demuxer, DemuxerOptions, Muxer, OwnedPacket, TrackInfo, TrackKind};
use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

/// Options shared by [`VideoStreamReader`] and [`AudioStreamReader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamReaderOptions {
    /// Container stream index to decode. `None` picks the first track of the reader's kind.
    pub stream_index: Option<usize>,
    /// Backend selection policy. `None` uses [`CodecRegistry::global`].
    pub policy: Option<CodecPolicy>,
    /// Pins the decoder to one backend (no fallback). `None` uses the registry's priority order.
    pub backend: Option<CodecBackendId>,
}

/// How [`VideoStreamReader::seek_to_pts`] positions the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekMode {
    /// The next frame is the keyframe at or before the target (fast scrubbing).
    Keyframe,
    /// Decode forward from that keyframe and drop frames before the target, so the next frame
    /// is the first one whose PTS is `>=` the target (frame-accurate scrubbing).
    Exact,
}

fn registry_for(policy: Option<CodecPolicy>) -> CodecRegistry {
    match policy {
        Some(p) => CodecRegistry::probe_with(p),
        None => CodecRegistry::global().clone(),
    }
}

/// Checks that `options.policy`, when set, agrees with an explicitly supplied registry.
fn check_registry_policy(
    registry: &CodecRegistry,
    options: StreamReaderOptions,
) -> Result<(), CodecError> {
    match options.policy {
        Some(p) if p != registry.policy() => Err(CodecError::Container(format!(
            "StreamReaderOptions::policy {p:?} conflicts with the explicit registry's policy {:?}",
            registry.policy()
        ))),
        _ => Ok(()),
    }
}

fn find_track(
    demuxer: &Demuxer,
    kind: TrackKind,
    stream_index: Option<usize>,
) -> Result<TrackInfo, CodecError> {
    let found = match stream_index {
        Some(idx) => demuxer
            .tracks()
            .iter()
            .find(|t| t.stream_index == idx && t.kind == kind),
        None => demuxer.tracks().iter().find(|t| t.kind == kind),
    };
    found.cloned().ok_or_else(|| {
        let what = match kind {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
        };
        CodecError::Container(match stream_index {
            Some(idx) => format!("no {what} track at stream_index={idx}"),
            None => format!("container has no {what} track"),
        })
    })
}

fn checked_time_base(tb: Rational) -> Result<Rational, CodecError> {
    if tb.num <= 0 || tb.den <= 0 {
        return Err(CodecError::Container(format!(
            "track has invalid time base {}/{}",
            tb.num, tb.den
        )));
    }
    Ok(tb)
}

/// `value * mul / div` rounded to nearest in 128-bit, saturating into `i64`.
fn rescale(value: i64, mul: i64, div: i64) -> i64 {
    if div == 0 {
        return 0;
    }
    let num = i128::from(value) * i128::from(mul);
    let d = i128::from(div);
    let half = d / 2;
    let q = if num >= 0 {
        (num + half) / d
    } else {
        (num - half) / d
    };
    i64::try_from(q).unwrap_or(if q < 0 { i64::MIN } else { i64::MAX })
}

fn us_to_pts(us: i64, tb: Rational) -> i64 {
    rescale(us, i64::from(tb.den), i64::from(tb.num) * 1_000_000)
}

fn empty_frame() -> VideoFrame {
    VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    }
}

/// Decodes one video track of a container file into reusable [`VideoFrame`]s.
pub struct VideoStreamReader {
    path: PathBuf,
    limits: DecodeLimits,
    demuxer: Demuxer,
    registry: CodecRegistry,
    track: TrackInfo,
    config: VideoStreamConfig,
    decoder: Box<dyn VideoDecoder>,
    backend: CodecBackendId,
    frame: VideoFrame,
    demux_done: bool,
    flushed: bool,
    /// Frames with PTS below this are dropped ([`SeekMode::Exact`]).
    discard_before: Option<i64>,
    /// Seek target whose landing has not yet been verified against the first decoded frame.
    verify_landing: Option<i64>,
}

impl VideoStreamReader {
    /// Opens the first video track of `path` with the global registry's hardware-first order.
    pub fn open(path: &Path, limits: &DecodeLimits) -> Result<Self, CodecError> {
        Self::open_with(path, limits, StreamReaderOptions::default())
    }

    /// Opens a video track with explicit stream, policy, and backend options.
    pub fn open_with(
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
    ) -> Result<Self, CodecError> {
        Self::open_inner(path, limits, options, || registry_for(options.policy))
    }

    /// Opens a video track decoding only through `registry` (for example
    /// [`CodecRegistry::royalty_free_only`]). The reader keeps a copy of `registry` and uses
    /// it for every seek, rewind and decoder re-creation. `options.policy` must be `None` or
    /// equal to the registry's policy; `options.backend` is still checked against `registry`.
    pub fn open_with_registry(
        registry: &CodecRegistry,
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
    ) -> Result<Self, CodecError> {
        check_registry_policy(registry, options)?;
        Self::open_inner(path, limits, options, || registry.clone())
    }

    fn open_inner(
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
        registry: impl FnOnce() -> CodecRegistry,
    ) -> Result<Self, CodecError> {
        let demuxer = Demuxer::open_with_options(path, limits, DemuxerOptions::annexb())?;
        let track = find_track(&demuxer, TrackKind::Video, options.stream_index)?;
        checked_time_base(track.time_base)?;
        let config = demuxer.video_stream_config(track.stream_index, *limits)?;
        let registry = registry();
        let decoder = match options.backend {
            Some(b) => registry.open_video_decoder_with_backend(b, &config)?,
            None => registry.open_video_decoder(&config)?,
        };
        let backend = decoder.backend();
        Ok(Self {
            path: path.to_path_buf(),
            limits: *limits,
            demuxer,
            registry,
            track,
            config,
            decoder,
            backend,
            frame: empty_frame(),
            demux_done: false,
            flushed: false,
            discard_before: None,
            verify_landing: None,
        })
    }

    /// Backend decoding this stream (stable across seeks).
    #[must_use]
    pub fn backend(&self) -> CodecBackendId {
        self.backend
    }

    /// Track metadata of the stream being decoded.
    #[must_use]
    pub fn track(&self) -> &TrackInfo {
        &self.track
    }

    /// Decoder configuration derived from the container (Annex B extradata for H.264/HEVC).
    #[must_use]
    pub fn config(&self) -> &VideoStreamConfig {
        &self.config
    }

    /// Decodes the next frame into `out`, reusing its buffers. Returns `Ok(false)` at the end of
    /// the stream after the decoder has been flushed.
    pub fn read_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError> {
        loop {
            if self.decoder.pull_frame_into(out)? {
                if let Some(target) = self.verify_landing.take()
                    && out.pts > target
                {
                    // The container landed after the target (sparse/missing index):
                    // rewind to the start and decode forward instead.
                    self.restart_from_beginning()?;
                    continue;
                }
                if let Some(min_pts) = self.discard_before {
                    if out.pts < min_pts {
                        continue;
                    }
                    self.discard_before = None;
                }
                return Ok(true);
            }
            if self.flushed {
                return Ok(false);
            }
            if self.demux_done {
                self.decoder.flush()?;
                self.flushed = true;
                continue;
            }
            match self.demuxer.next_packet()? {
                None => self.demux_done = true,
                Some(pkt) if pkt.stream_index == self.track.stream_index => {
                    self.decoder.push_packet(&pkt.as_encoded())?;
                }
                Some(_) => {}
            }
        }
    }

    /// Decodes the next frame into the reader's internal reusable frame.
    pub fn next_frame(&mut self) -> Result<Option<&VideoFrame>, CodecError> {
        let mut frame = std::mem::replace(&mut self.frame, empty_frame());
        let res = self.read_frame_into(&mut frame);
        self.frame = frame;
        Ok(if res? { Some(&self.frame) } else { None })
    }

    /// Seeks to `pts` (in [`TrackInfo::time_base`] units of this track).
    ///
    /// The container seeks backward to the nearest keyframe at or before `pts`. With
    /// [`SeekMode::Keyframe`] the next frame is that keyframe; with [`SeekMode::Exact`] frames
    /// before `pts` are decoded and dropped. If the container lands after `pts`, the reader
    /// rewinds to the start of the file so the landing guarantee always holds.
    pub fn seek_to_pts(&mut self, pts: i64, mode: SeekMode) -> Result<(), CodecError> {
        match self.demuxer.seek_to_pts(self.track.stream_index, pts) {
            Ok(()) => self.reset_decoder()?,
            // No index entry at or before `pts` (e.g. target before the first keyframe).
            Err(_) => self.restart_from_beginning()?,
        }
        self.discard_before = (mode == SeekMode::Exact).then_some(pts);
        self.verify_landing = Some(pts);
        Ok(())
    }

    /// Seeks to `us` microseconds (converted with this track's time base) using `mode`.
    pub fn seek_to_timestamp_us(&mut self, us: i64, mode: SeekMode) -> Result<(), CodecError> {
        if us < 0 {
            return Err(CodecError::Container(format!(
                "seek timestamp {us} us must be >= 0"
            )));
        }
        self.seek_to_pts(us_to_pts(us, self.track.time_base), mode)
    }

    /// Re-opens the container and decoder at the first frame.
    pub fn rewind(&mut self) -> Result<(), CodecError> {
        self.restart_from_beginning()?;
        self.discard_before = None;
        self.verify_landing = None;
        Ok(())
    }

    fn restart_from_beginning(&mut self) -> Result<(), CodecError> {
        self.demuxer =
            Demuxer::open_with_options(&self.path, &self.limits, DemuxerOptions::annexb())?;
        self.reset_decoder()
    }

    fn reset_decoder(&mut self) -> Result<(), CodecError> {
        self.decoder = self
            .registry
            .open_video_decoder_with_backend(self.backend, &self.config)?;
        self.demux_done = false;
        self.flushed = false;
        Ok(())
    }
}

fn empty_audio(config: &AudioStreamConfig) -> AudioBuffer {
    AudioBuffer {
        sample_rate: config.sample_rate,
        channels: config.channels,
        format: config.sample_format,
        data: Vec::new(),
    }
}

/// A seek begins this part of a second before its target. Opus needs 80 ms, and the longest blocks
/// of the others are a little longer.
const PREROLL_PER_SECOND: u32 = 10;

/// Decodes one audio track of a container file into reusable [`AudioBuffer`]s with
/// sample-exact seeking.
pub struct AudioStreamReader {
    path: PathBuf,
    limits: DecodeLimits,
    demuxer: Demuxer,
    registry: CodecRegistry,
    track: TrackInfo,
    config: AudioStreamConfig,
    decoder: Box<dyn AudioDecoder>,
    backend: CodecBackendId,
    buffer: AudioBuffer,
    demux_done: bool,
    flushed: bool,
    /// Sample index of the next decoded sample frame, once known from the first samples.
    position: Option<i64>,
    /// Sample index at which the last packet begins that the decoder got.
    pushed: i64,
    /// Nothing has been decoded yet since the beginning of the stream.
    from_start: bool,
    /// Sample index of the first sample frame of the stream, once it was decoded.
    first: Option<i64>,
    /// Sample frames before this index are dropped (after a seek).
    discard_before: Option<i64>,
    /// Whether the first samples after a seek must be checked for landing after the target.
    check_landing: bool,
}

impl AudioStreamReader {
    /// Opens the first audio track of `path` with the global registry's priority order.
    pub fn open(path: &Path, limits: &DecodeLimits) -> Result<Self, CodecError> {
        Self::open_with(path, limits, StreamReaderOptions::default())
    }

    /// Opens an audio track with explicit stream, policy, and backend options.
    pub fn open_with(
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
    ) -> Result<Self, CodecError> {
        Self::open_inner(path, limits, options, || registry_for(options.policy))
    }

    /// Opens an audio track decoding only through `registry` (for example
    /// [`CodecRegistry::royalty_free_only`]). The reader keeps a copy of `registry` and uses
    /// it for every seek, rewind and decoder re-creation. `options.policy` must be `None` or
    /// equal to the registry's policy; `options.backend` is still checked against `registry`.
    pub fn open_with_registry(
        registry: &CodecRegistry,
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
    ) -> Result<Self, CodecError> {
        check_registry_policy(registry, options)?;
        Self::open_inner(path, limits, options, || registry.clone())
    }

    fn open_inner(
        path: &Path,
        limits: &DecodeLimits,
        options: StreamReaderOptions,
        registry: impl FnOnce() -> CodecRegistry,
    ) -> Result<Self, CodecError> {
        let demuxer = Self::open_demuxer(path, limits)?;
        let track = find_track(&demuxer, TrackKind::Audio, options.stream_index)?;
        checked_time_base(track.time_base)?;
        let config = demuxer.audio_stream_config(track.stream_index, *limits)?;
        if config.sample_rate == 0 {
            return Err(CodecError::Container(
                "audio track has no sample rate".into(),
            ));
        }
        let registry = registry();
        let decoder = match options.backend {
            Some(b) => registry.open_audio_decoder_with_backend(b, &config)?,
            None => registry.open_audio_decoder(&config)?,
        };
        let backend = decoder.backend();
        let buffer = empty_audio(&config);
        Ok(Self {
            path: path.to_path_buf(),
            limits: *limits,
            demuxer,
            registry,
            track,
            config,
            decoder,
            backend,
            buffer,
            demux_done: false,
            flushed: false,
            position: None,
            pushed: 0,
            from_start: true,
            first: None,
            discard_before: None,
            check_landing: false,
        })
    }

    fn open_demuxer(path: &Path, limits: &DecodeLimits) -> Result<Demuxer, CodecError> {
        let options = DemuxerOptions {
            annexb_h264_hevc: false,
            aac_adts_to_asc: true,
        };
        Ok(Demuxer::open_with_options(path, limits, options)?)
    }

    /// Backend decoding this stream (stable across seeks).
    #[must_use]
    pub fn backend(&self) -> CodecBackendId {
        self.backend
    }

    #[must_use]
    pub fn track(&self) -> &TrackInfo {
        &self.track
    }

    #[must_use]
    pub fn config(&self) -> &AudioStreamConfig {
        &self.config
    }

    /// Sample-frame index of the next sample [`AudioStreamReader::read_audio_into`] returns,
    /// once the stream position is known (after the first packet).
    #[must_use]
    pub fn sample_position(&self) -> Option<i64> {
        self.position
    }

    fn pts_to_sample(&self, pts: i64) -> i64 {
        let tb = self.track.time_base;
        rescale(
            pts,
            i64::from(tb.num) * i64::from(self.config.sample_rate),
            i64::from(tb.den),
        )
    }

    fn sample_to_pts(&self, sample: i64) -> i64 {
        let tb = self.track.time_base;
        // Floor so the container lands at or before the target sample.
        let num = i128::from(sample) * i128::from(tb.den);
        let den = i128::from(tb.num) * i128::from(self.config.sample_rate);
        i64::try_from(num.div_euclid(den)).unwrap_or(i64::MAX)
    }

    /// Decodes the next chunk of interleaved samples into `out`, reusing its allocation.
    /// Returns `Ok(false)` at end of stream.
    pub fn read_audio_into(&mut self, out: &mut AudioBuffer) -> Result<bool, CodecError> {
        loop {
            if self.decoder.pull_audio(out)? {
                let frames = i64::try_from(out.frame_count()).unwrap_or(i64::MAX);
                // The first samples belong to the packet that they came with. Those before it may
                // only have prepared the decoder, as in Vorbis.
                let start = self.position.unwrap_or(self.pushed);
                if std::mem::replace(&mut self.from_start, false) {
                    self.first = Some(start);
                }
                if std::mem::replace(&mut self.check_landing, false)
                    && self.discard_before.is_some_and(|target| start > target)
                {
                    // Landed after the target: rewind and decode forward from the start.
                    self.restart_from_beginning()?;
                    continue;
                }
                self.position = Some(start.saturating_add(frames));
                if let Some(target) = self.discard_before {
                    let end = start.saturating_add(frames);
                    if end <= target {
                        continue;
                    }
                    self.discard_before = None;
                    if target > start {
                        let drop_frames = usize::try_from(target - start).unwrap_or(usize::MAX);
                        let bytes_per_frame =
                            usize::from(out.channels) * out.format.bytes_per_sample();
                        out.data
                            .drain(..drop_frames.saturating_mul(bytes_per_frame));
                    }
                }
                if out.data.is_empty() {
                    continue;
                }
                return Ok(true);
            }
            if self.flushed {
                return Ok(false);
            }
            if self.demux_done {
                self.decoder.flush()?;
                self.flushed = true;
                continue;
            }
            match self.demuxer.next_packet()? {
                None => self.demux_done = true,
                Some(pkt) if pkt.stream_index == self.track.stream_index => {
                    self.on_packet(&pkt)?;
                }
                Some(_) => {}
            }
        }
    }

    fn on_packet(&mut self, pkt: &OwnedPacket) -> Result<(), CodecError> {
        self.pushed = self.pts_to_sample(pkt.pts);
        self.decoder.push_packet(&pkt.as_encoded())
    }

    /// Decodes the next chunk into the reader's internal reusable buffer.
    pub fn next_audio(&mut self) -> Result<Option<&AudioBuffer>, CodecError> {
        let mut buf = std::mem::replace(&mut self.buffer, empty_audio(&self.config));
        let res = self.read_audio_into(&mut buf);
        self.buffer = buf;
        Ok(if res? { Some(&self.buffer) } else { None })
    }

    /// Seeks so the next sample returned is sample frame `sample` (0-based from stream start).
    pub fn seek_to_sample(&mut self, sample: i64) -> Result<(), CodecError> {
        if sample < 0 {
            return Err(CodecError::Container(format!(
                "seek sample {sample} must be >= 0"
            )));
        }
        // Decoders of lossy streams need some packets before what they give is right.
        let early = sample - i64::from(self.config.sample_rate / PREROLL_PER_SECOND);
        if early <= 0 {
            self.restart_from_beginning()?;
            self.discard_before = Some(sample);
            return Ok(());
        }
        let pts = self.sample_to_pts(early);
        let landed_in_index = match self.demuxer.seek_to_pts(self.track.stream_index, pts) {
            Ok(()) => {
                self.reset_decoder()?;
                true
            }
            // No index entry at or before the target: decode forward from the start.
            Err(_) => {
                self.restart_from_beginning()?;
                false
            }
        };
        self.check_landing = landed_in_index;
        self.discard_before = Some(sample);
        Ok(())
    }

    /// Seeks so the next sample returned is the one that comes `frame` samples after the first of
    /// the stream, whatever time that one has.
    pub fn seek_to_frame(&mut self, frame: u64) -> Result<(), CodecError> {
        let first = match self.first {
            Some(first) => first,
            None => {
                self.restart_from_beginning()?;
                self.discard_before = None;
                self.next_audio()?;
                self.first.unwrap_or(0)
            }
        };
        let sample = first.saturating_add_unsigned(frame);
        if sample < 0 {
            // Some streams begin before time zero.
            self.restart_from_beginning()?;
            self.discard_before = Some(sample);
            return Ok(());
        }
        self.seek_to_sample(sample)
    }

    /// Seeks to `us` microseconds from stream start, sample-exact.
    pub fn seek_to_timestamp_us(&mut self, us: i64) -> Result<(), CodecError> {
        if us < 0 {
            return Err(CodecError::Container(format!(
                "seek timestamp {us} us must be >= 0"
            )));
        }
        self.seek_to_sample(rescale(us, i64::from(self.config.sample_rate), 1_000_000))
    }

    /// Re-opens the container and decoder at the first sample.
    pub fn rewind(&mut self) -> Result<(), CodecError> {
        self.restart_from_beginning()?;
        self.discard_before = None;
        Ok(())
    }

    fn restart_from_beginning(&mut self) -> Result<(), CodecError> {
        self.demuxer = Self::open_demuxer(&self.path, &self.limits)?;
        self.reset_decoder()?;
        self.from_start = true;
        self.check_landing = false;
        Ok(())
    }

    fn reset_decoder(&mut self) -> Result<(), CodecError> {
        self.decoder = self
            .registry
            .open_audio_decoder_with_backend(self.backend, &self.config)?;
        self.demux_done = false;
        self.flushed = false;
        self.position = None;
        self.from_start = false;
        Ok(())
    }
}

struct WriterVideo {
    encoder: Box<dyn VideoEncoder>,
    stream: usize,
    time_base: Rational,
    frames: u64,
}

struct WriterAudio {
    encoder: Box<dyn AudioEncoder>,
    stream: usize,
    time_base: Rational,
    format: AudioSampleFormat,
    sample_rate: u32,
    channels: u16,
}

/// Encodes video frames and/or audio through [`CodecRegistry`] and muxes them into one file.
pub struct MediaStreamWriter {
    muxer: Option<Muxer>,
    video: Option<WriterVideo>,
    audio: Option<WriterAudio>,
    packet: Vec<u8>,
}

impl MediaStreamWriter {
    /// Creates `path` (FFmpeg muxer `format_name`, e.g. `"matroska"`, or inferred from the
    /// extension) with an optional video and an optional audio stream, using the global registry.
    pub fn create(
        path: &Path,
        format_name: Option<&str>,
        video: Option<&VideoStreamConfig>,
        audio: Option<&AudioStreamConfig>,
    ) -> Result<Self, CodecError> {
        Self::create_with_registry(CodecRegistry::global(), path, format_name, video, audio)
    }

    /// Same as [`MediaStreamWriter::create`] with an explicit registry.
    pub fn create_with_registry(
        registry: &CodecRegistry,
        path: &Path,
        format_name: Option<&str>,
        video: Option<&VideoStreamConfig>,
        audio: Option<&AudioStreamConfig>,
    ) -> Result<Self, CodecError> {
        if video.is_none() && audio.is_none() {
            return Err(CodecError::Container(
                "MediaStreamWriter needs a video or an audio stream".into(),
            ));
        }
        reject_link(path)?;
        let mut muxer = Muxer::create(path, format_name)?;
        let video = match video {
            Some(cfg) => {
                let encoder = registry.open_video_encoder(cfg)?;
                let stream = muxer.add_video_stream(cfg, encoder.extradata())?;
                Some(WriterVideo {
                    encoder,
                    stream,
                    time_base: checked_time_base(cfg.time_base)?,
                    frames: 0,
                })
            }
            None => None,
        };
        let audio = match audio {
            Some(cfg) => {
                let encoder = registry.open_audio_encoder(cfg)?;
                let stream = muxer.add_audio_stream(cfg, encoder.extradata())?;
                let sr = i32::try_from(cfg.sample_rate).map_err(|_| {
                    CodecError::Container("audio sample_rate exceeds i32::MAX".into())
                })?;
                Some(WriterAudio {
                    encoder,
                    stream,
                    // Audio encoders stamp packets in samples.
                    time_base: checked_time_base(Rational::new(1, sr))?,
                    format: cfg.sample_format,
                    sample_rate: cfg.sample_rate,
                    channels: cfg.channels,
                })
            }
            None => None,
        };
        muxer.start()?;
        Ok(Self {
            muxer: Some(muxer),
            video,
            audio,
            packet: Vec::new(),
        })
    }

    #[must_use]
    pub fn video_backend(&self) -> Option<CodecBackendId> {
        self.video.as_ref().map(|v| v.encoder.backend())
    }

    #[must_use]
    pub fn audio_backend(&self) -> Option<CodecBackendId> {
        self.audio.as_ref().map(|a| a.encoder.backend())
    }

    /// Number of video frames submitted so far.
    #[must_use]
    pub fn video_frames_written(&self) -> u64 {
        self.video.as_ref().map_or(0, |v| v.frames)
    }

    fn muxer(&mut self) -> Result<&mut Muxer, CodecError> {
        self.muxer
            .as_mut()
            .ok_or_else(|| CodecError::Container("MediaStreamWriter already finished".into()))
    }

    /// Encodes one video frame (its `pts` is in the video config's time base) and muxes the
    /// resulting packets.
    pub fn write_video_frame(&mut self, frame: &VideoFrame) -> Result<(), CodecError> {
        let Some(mut video) = self.video.take() else {
            return Err(CodecError::Container(
                "MediaStreamWriter has no video stream".into(),
            ));
        };
        let res = video
            .encoder
            .push_frame(frame)
            .and_then(|()| self.drain_video(&mut video));
        if res.is_ok() {
            video.frames += 1;
        }
        self.video = Some(video);
        res
    }

    /// Encodes interleaved audio samples matching the audio config and muxes the packets.
    pub fn write_audio(&mut self, buffer: &AudioBuffer) -> Result<(), CodecError> {
        let Some(mut audio) = self.audio.take() else {
            return Err(CodecError::Container(
                "MediaStreamWriter has no audio stream".into(),
            ));
        };
        let res = if buffer.sample_rate != audio.sample_rate
            || buffer.channels != audio.channels
            || buffer.format != audio.format
        {
            Err(CodecError::Container(format!(
                "audio buffer {} Hz/{} ch/{:?} does not match stream {} Hz/{} ch/{:?}",
                buffer.sample_rate,
                buffer.channels,
                buffer.format,
                audio.sample_rate,
                audio.channels,
                audio.format
            )))
        } else {
            audio
                .encoder
                .push_audio(buffer)
                .and_then(|()| self.drain_audio(&mut audio))
        };
        self.audio = Some(audio);
        res
    }

    fn drain_video(&mut self, video: &mut WriterVideo) -> Result<(), CodecError> {
        while let Some(meta) = video.encoder.pull_packet(&mut self.packet)? {
            let pkt = EncodedPacket {
                data: &self.packet,
                pts: meta.pts,
                dts: meta.dts,
                duration: meta.duration,
                is_keyframe: meta.is_keyframe,
            };
            self.muxer
                .as_mut()
                .ok_or_else(|| CodecError::Container("MediaStreamWriter already finished".into()))?
                .write_packet(video.stream, &pkt, video.time_base)?;
        }
        Ok(())
    }

    fn drain_audio(&mut self, audio: &mut WriterAudio) -> Result<(), CodecError> {
        while let Some(meta) = audio.encoder.pull_packet(&mut self.packet)? {
            let pkt = EncodedPacket {
                data: &self.packet,
                pts: meta.pts,
                dts: meta.dts,
                duration: meta.duration,
                is_keyframe: meta.is_keyframe,
            };
            self.muxer
                .as_mut()
                .ok_or_else(|| CodecError::Container("MediaStreamWriter already finished".into()))?
                .write_packet(audio.stream, &pkt, audio.time_base)?;
        }
        Ok(())
    }

    /// Flushes both encoders, writes the container trailer, and closes the file.
    pub fn finish(mut self) -> Result<(), CodecError> {
        self.muxer()?;
        if let Some(mut video) = self.video.take() {
            video.encoder.finish()?;
            self.drain_video(&mut video)?;
        }
        if let Some(mut audio) = self.audio.take() {
            audio.encoder.finish()?;
            self.drain_audio(&mut audio)?;
        }
        let muxer = self
            .muxer
            .take()
            .ok_or_else(|| CodecError::Container("MediaStreamWriter already finished".into()))?;
        muxer.finish()?;
        Ok(())
    }
}

/// Refuses an output `path` that is a symbolic link (existing or dangling) or, on Windows, a
/// reparse point, so FFmpeg's `avio_open` never writes through a link to another file.
/// Mirrors `color::boundary::check_no_links`.
fn reject_link(path: &Path) -> Result<(), CodecError> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    let refused = || {
        CodecError::Container(format!(
            "refusing to write through a link: {}",
            path.display()
        ))
    };
    if meta.file_type().is_symlink() {
        return Err(refused());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(refused());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescale_rounds_to_nearest_and_saturates() {
        assert_eq!(rescale(1_000, 48_000, 1_000), 48_000);
        assert_eq!(rescale(1, 1, 3), 0);
        assert_eq!(rescale(2, 1, 3), 1);
        assert_eq!(rescale(-2, 1, 3), -1);
        assert_eq!(rescale(i64::MAX, 4, 1), i64::MAX);
        assert_eq!(rescale(5, 1, 0), 0);
        assert_eq!(us_to_pts(1_000_000, Rational::new(1, 90_000)), 90_000);
        assert_eq!(us_to_pts(33_333, Rational::new(1, 30)), 1);
    }

    #[test]
    fn invalid_time_base_is_rejected() {
        assert!(checked_time_base(Rational::new(0, 1)).is_err());
        assert!(checked_time_base(Rational::new(1, -5)).is_err());
        assert_eq!(
            checked_time_base(Rational::new(1, 1000)).unwrap(),
            Rational::new(1, 1000)
        );
    }
}
