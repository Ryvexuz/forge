//! Background disk streaming worker thread for long music and ambience tracks.
//!
//! - Decodes WAV directly in chunks via a pure-Rust frame reader, and FLAC / Ogg Vorbis / Ogg Opus
//!   via `mediaio::pipeline::AudioStreamReader` (LGPL-2.1+ FFmpeg 9.1 royalty-free decoders).
//! - Streams decoded interleaved `f32` samples into a pre-allocated lock-free `SpscRing<f32>`.
//! - Handles seamless loop seeking on the worker thread; the audio callback only pops from the
//!   lock-free ring into a pre-allocated sliding staging window and NEVER touches disk, locks, or
//!   allocates.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use audio_device::ring::{SpscConsumer, SpscProducer, SpscRing};
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{AudioCodec, CodecRegistry};
use mediaio::pipeline::{AudioStreamReader, StreamReaderOptions};

use crate::decode::{AudioFileFormat, append_audio_buffer_as_f32, probe_audio_file};
use crate::error::AudioError;
use crate::limits::AudioLimits;
use crate::resampler::LoopRegion;

/// Lock-free ring buffer capacity per active stream in frames (~0.68 s at 48 kHz).
const STREAM_RING_FRAMES: usize = 32_768;
/// Initial frames decoded synchronously on open so playback begins without underrun.
const STREAM_PREFILL_FRAMES: usize = 16_384;
/// Frames decoded per worker refill chunk.
const WORKER_CHUNK_FRAMES: usize = 2_048;
/// Pre-allocated audio-thread sliding window size in frames (gives full sinc tap look-behind/ahead).
pub(crate) const STREAM_STAGING_FRAMES: usize = 1_024;
/// Number of look-behind frames retained in the sliding window for resampler left taps.
pub(crate) const STREAM_KEEP_LEFT_FRAMES: usize = 36;

/// Audio-thread consumer side of an active disk stream (zero allocations during playback).
///
/// Created on the game thread and moved to the mixer via `Command::PlayStream`, then returned
/// via `RetiredResource::Stream` when finished so deallocation happens off the audio thread.
pub struct StreamVoiceSource {
    consumer: SpscConsumer<f32>,
    stop_flag: Arc<AtomicBool>,
    eof_flag: Arc<AtomicBool>,
    error_flag: Arc<AtomicBool>,
    sample_rate: u32,
    channels: u16,
    loop_region: Option<LoopRegion>,
    staging: Box<[f32]>,
    valid_frames: usize,
    read_pos: f64,
    stream_frame_cursor: f64,
}

impl std::fmt::Debug for StreamVoiceSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamVoiceSource")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("valid_frames", &self.valid_frames)
            .field("read_pos", &self.read_pos)
            .finish_non_exhaustive()
    }
}

impl StreamVoiceSource {
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.channels
    }

    #[must_use]
    pub const fn loop_region(&self) -> Option<LoopRegion> {
        self.loop_region
    }

    #[must_use]
    pub const fn stream_frame_cursor(&self) -> f64 {
        self.stream_frame_cursor
    }

    /// Signals the background worker thread to close this stream (lock-free atomic store).
    pub fn signal_stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
    }

    /// Refills the pre-allocated staging window from the lock-free ring without allocating.
    pub(crate) fn refill_window(&mut self) {
        let ch = usize::from(self.channels);
        if ch == 0 {
            return;
        }
        // Shift consumed frames left once cursor passes look-behind margin.
        let floor_pos = self.read_pos.floor() as isize;
        if floor_pos > STREAM_KEEP_LEFT_FRAMES as isize {
            let drop_frames = (floor_pos as usize - STREAM_KEEP_LEFT_FRAMES).min(self.valid_frames);
            if drop_frames > 0 {
                let remaining = self.valid_frames - drop_frames;
                if remaining > 0 {
                    self.staging
                        .copy_within(drop_frames * ch..self.valid_frames * ch, 0);
                }
                self.valid_frames = remaining;
                self.read_pos -= drop_frames as f64;
            }
        }

        let free_frames = STREAM_STAGING_FRAMES.saturating_sub(self.valid_frames);
        if free_frames == 0 {
            return;
        }
        let avail_frames = self.consumer.len() / ch;
        let to_pop_frames = free_frames.min(avail_frames);
        if to_pop_frames > 0 {
            let start = self.valid_frames * ch;
            let end = start + to_pop_frames * ch;
            let got = self.consumer.pop_slice(&mut self.staging[start..end]);
            self.valid_frames += got / ch;
        }
    }

    #[inline]
    pub(crate) fn staging_samples(&self) -> &[f32] {
        &self.staging
    }

    #[inline]
    pub(crate) const fn valid_frames(&self) -> usize {
        self.valid_frames
    }

    #[inline]
    pub(crate) const fn read_pos(&self) -> f64 {
        self.read_pos
    }

    /// Advances the local window cursor and logical stream frame cursor (wrapping on loop).
    #[inline]
    pub(crate) fn advance(&mut self, delta: f64) {
        self.read_pos += delta;
        self.stream_frame_cursor += delta;
        if let Some(lr) = self.loop_region {
            let end = lr.end_frame as f64;
            let start = lr.start_frame as f64;
            let len = end - start;
            if len > 0.0 && self.stream_frame_cursor >= end {
                self.stream_frame_cursor = start + (self.stream_frame_cursor - end) % len;
            }
        }
    }

    /// Returns `true` when the stream has reached EOF (or error) and drained its buffered samples.
    #[inline]
    pub(crate) fn is_exhausted(&self) -> bool {
        let done = self.eof_flag.load(Ordering::Acquire) || self.error_flag.load(Ordering::Acquire);
        done && self.consumer.is_empty() && self.read_pos >= self.valid_frames as f64
    }
}

/// Chunked pure-Rust WAV streaming reader supporting U8, I16, I24, I32, and F32 PCM.
struct WavStreamDecoder {
    reader: BufReader<File>,
    sample_rate: u32,
    channels: u16,
    format: AudioSampleFormat,
    data_offset: u64,
    total_frames: u64,
    current_frame: u64,
    raw_buf: Vec<u8>,
}

impl WavStreamDecoder {
    fn open(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        let mut file =
            File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
        let file_len = file
            .metadata()
            .map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?
            .len();
        limits.check_file_size(file_len)?;

        let mut riff_hdr = [0u8; 12];
        file.read_exact(&mut riff_hdr)
            .map_err(|_| AudioError::DamagedFile("WAV header truncated".into()))?;
        if &riff_hdr[0..4] != b"RIFF" || &riff_hdr[8..12] != b"WAVE" {
            return Err(AudioError::DamagedFile("not a RIFF/WAVE file".into()));
        }
        let declared_riff = u64::from(u32::from_le_bytes([
            riff_hdr[4],
            riff_hdr[5],
            riff_hdr[6],
            riff_hdr[7],
        ]));
        let total_expected = declared_riff.saturating_add(8);
        if total_expected > file_len {
            return Err(AudioError::DamagedFile(format!(
                "WAV RIFF size {total_expected} exceeds file length {file_len}"
            )));
        }

        let mut pos: u64 = 12;
        let mut fmt_info: Option<(u32, u16, u16, AudioSampleFormat)> = None;
        let mut data_info: Option<(u64, u64)> = None;

        while pos + 8 <= total_expected {
            file.seek(SeekFrom::Start(pos))
                .map_err(|e| AudioError::Io(e.to_string()))?;
            let mut ch_hdr = [0u8; 8];
            file.read_exact(&mut ch_hdr)
                .map_err(|_| AudioError::DamagedFile("WAV chunk header truncated".into()))?;
            let tag = &ch_hdr[0..4];
            let chunk_len = u64::from(u32::from_le_bytes([
                ch_hdr[4], ch_hdr[5], ch_hdr[6], ch_hdr[7],
            ]));
            let payload_start = pos + 8;
            if payload_start.saturating_add(chunk_len) > total_expected {
                return Err(AudioError::DamagedFile(
                    "WAV chunk exceeds RIFF length".into(),
                ));
            }
            if tag == b"fmt " {
                if !(16..=65_536).contains(&chunk_len) {
                    return Err(AudioError::DamagedFile(format!(
                        "invalid WAV fmt chunk size {chunk_len}"
                    )));
                }
                let mut payload = vec![0u8; chunk_len as usize];
                file.read_exact(&mut payload)
                    .map_err(|_| AudioError::DamagedFile("truncated WAV fmt chunk".into()))?;
                let fmt_tag = u16::from_le_bytes([payload[0], payload[1]]);
                let channels = u16::from_le_bytes([payload[2], payload[3]]);
                let sample_rate =
                    u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                let block_align = u16::from_le_bytes([payload[12], payload[13]]);
                let bits = u16::from_le_bytes([payload[14], payload[15]]);
                let format = match (fmt_tag, bits) {
                    (1, 8) => AudioSampleFormat::U8,
                    (1, 16) => AudioSampleFormat::I16,
                    (1, 24) => AudioSampleFormat::I24,
                    (1, 32) => AudioSampleFormat::I32,
                    (3, 32) => AudioSampleFormat::F32,
                    (0xFFFE, b) if payload.len() >= 40 => {
                        let sub = u16::from_le_bytes([payload[24], payload[25]]);
                        match (sub, b) {
                            (1, 8) => AudioSampleFormat::U8,
                            (1, 16) => AudioSampleFormat::I16,
                            (1, 24) => AudioSampleFormat::I24,
                            (1, 32) => AudioSampleFormat::I32,
                            (3, 32) => AudioSampleFormat::F32,
                            _ => {
                                return Err(AudioError::UnsupportedFormat(format!(
                                    "unsupported extensible WAV subformat tag={sub} bits={b}"
                                )));
                            }
                        }
                    }
                    _ => {
                        return Err(AudioError::UnsupportedFormat(format!(
                            "unsupported WAV format tag={fmt_tag} bits={bits}"
                        )));
                    }
                };
                limits.check_format(sample_rate, channels)?;
                let expected_align = channels.saturating_mul(format.bytes_per_sample() as u16);
                if block_align != expected_align {
                    return Err(AudioError::DamagedFile(format!(
                        "WAV block_align {block_align} != expected {expected_align}"
                    )));
                }
                fmt_info = Some((sample_rate, channels, block_align, format));
            } else if tag == b"data" && data_info.is_none() {
                data_info = Some((payload_start, chunk_len));
            }
            pos = payload_start + chunk_len + (chunk_len & 1);
        }

        let (sample_rate, channels, block_align, format) =
            fmt_info.ok_or_else(|| AudioError::DamagedFile("WAV missing fmt chunk".into()))?;
        let (data_offset, data_len) =
            data_info.ok_or_else(|| AudioError::DamagedFile("WAV missing data chunk".into()))?;
        let frame_bytes = u64::from(block_align);
        if frame_bytes == 0 || !data_len.is_multiple_of(frame_bytes) {
            return Err(AudioError::DamagedFile(
                "WAV data size is not aligned to whole frames".into(),
            ));
        }
        let total_frames = data_len / frame_bytes;
        if total_frames == 0 {
            return Err(AudioError::DamagedFile(
                "WAV contains 0 audio frames".into(),
            ));
        }
        if total_frames > limits.max_frames {
            return Err(AudioError::LimitsExceeded(format!(
                "WAV frame count {total_frames} exceeds max_frames {}",
                limits.max_frames
            )));
        }
        let dur = total_frames as f64 / f64::from(sample_rate);
        if dur > limits.max_duration_secs {
            return Err(AudioError::LimitsExceeded(format!(
                "WAV duration {dur:.3} s exceeds max_duration_secs {:.3} s",
                limits.max_duration_secs
            )));
        }

        file.seek(SeekFrom::Start(data_offset))
            .map_err(|e| AudioError::Io(e.to_string()))?;

        Ok(Self {
            reader: BufReader::new(file),
            sample_rate,
            channels,
            format,
            data_offset,
            total_frames,
            current_frame: 0,
            raw_buf: Vec::new(),
        })
    }

    fn seek_frame(&mut self, frame: u64) -> Result<(), AudioError> {
        let clamped = frame.min(self.total_frames);
        let frame_bytes = u64::from(self.channels) * (self.format.bytes_per_sample() as u64);
        self.reader
            .seek(SeekFrom::Start(self.data_offset + clamped * frame_bytes))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        self.current_frame = clamped;
        Ok(())
    }

    fn read_frames(
        &mut self,
        max_frames: usize,
        out_f32: &mut Vec<f32>,
    ) -> Result<usize, AudioError> {
        let remaining = self.total_frames.saturating_sub(self.current_frame);
        let to_read = (max_frames as u64).min(remaining) as usize;
        if to_read == 0 {
            return Ok(0);
        }
        let frame_bytes = usize::from(self.channels) * self.format.bytes_per_sample();
        let byte_len = to_read * frame_bytes;
        self.raw_buf.resize(byte_len, 0);
        self.reader
            .read_exact(&mut self.raw_buf)
            .map_err(|e| AudioError::DamagedFile(format!("WAV stream read failed: {e}")))?;
        let chunk = AudioBuffer {
            sample_rate: self.sample_rate,
            channels: self.channels,
            format: self.format,
            data: std::mem::take(&mut self.raw_buf),
        };
        let frames = append_audio_buffer_as_f32(&chunk, out_f32)?;
        self.raw_buf = chunk.data;
        self.current_frame += frames as u64;
        Ok(frames)
    }
}

enum BackendStreamDecoder {
    Wav(WavStreamDecoder),
    Mediaio {
        reader: Box<AudioStreamReader>,
        chunk: AudioBuffer,
        sample_rate: u32,
        channels: u16,
        current_frame: u64,
        limits: AudioLimits,
    },
}

impl BackendStreamDecoder {
    fn open(path: &Path, limits: &AudioLimits) -> Result<Self, AudioError> {
        let (fmt, _) = probe_audio_file(path, limits)?;
        if fmt == AudioFileFormat::Wav {
            return Ok(Self::Wav(WavStreamDecoder::open(path, limits)?));
        }

        let mediaio_limits = limits.to_mediaio_limits();
        let registry = CodecRegistry::royalty_free_only();
        let reader = AudioStreamReader::open_with_registry(
            &registry,
            path,
            &mediaio_limits,
            StreamReaderOptions::default(),
        )
        .map_err(|e| match e {
            mediaio::codec::CodecError::LimitsExceeded(msg) => AudioError::LimitsExceeded(msg),
            mediaio::codec::CodecError::Unavailable { guidance, .. } => {
                AudioError::UnsupportedFormat(guidance)
            }
            other => AudioError::DamagedFile(other.to_string()),
        })?;

        let cfg = reader.config().clone();
        match cfg.codec {
            AudioCodec::Flac | AudioCodec::Vorbis | AudioCodec::Opus => {}
            other => {
                return Err(AudioError::UnsupportedFormat(format!(
                    "codec `{other}` is not supported for game-audio streaming"
                )));
            }
        }
        limits.check_format(cfg.sample_rate, cfg.channels)?;
        let chunk = AudioBuffer {
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            format: cfg.sample_format,
            data: Vec::new(),
        };
        Ok(Self::Mediaio {
            reader: Box::new(reader),
            chunk,
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            current_frame: 0,
            limits: *limits,
        })
    }

    fn sample_rate(&self) -> u32 {
        match self {
            Self::Wav(w) => w.sample_rate,
            Self::Mediaio { sample_rate, .. } => *sample_rate,
        }
    }

    fn channels(&self) -> u16 {
        match self {
            Self::Wav(w) => w.channels,
            Self::Mediaio { channels, .. } => *channels,
        }
    }

    fn current_frame(&self) -> u64 {
        match self {
            Self::Wav(w) => w.current_frame,
            Self::Mediaio { current_frame, .. } => *current_frame,
        }
    }

    fn seek_frame(&mut self, frame: u64) -> Result<(), AudioError> {
        match self {
            Self::Wav(w) => w.seek_frame(frame),
            Self::Mediaio {
                reader,
                current_frame,
                ..
            } => {
                let done = match frame {
                    0 => reader.rewind(),
                    _ => reader.seek_to_frame(frame),
                };
                done.map_err(|e| AudioError::DamagedFile(e.to_string()))?;
                *current_frame = frame;
                Ok(())
            }
        }
    }

    fn read_chunk(
        &mut self,
        max_frames: usize,
        out_f32: &mut Vec<f32>,
    ) -> Result<usize, AudioError> {
        match self {
            Self::Wav(w) => w.read_frames(max_frames, out_f32),
            Self::Mediaio {
                reader,
                chunk,
                sample_rate,
                channels,
                current_frame,
                limits,
            } => {
                let got = reader.read_audio_into(chunk).map_err(|e| match e {
                    mediaio::codec::CodecError::LimitsExceeded(msg) => {
                        AudioError::LimitsExceeded(msg)
                    }
                    other => AudioError::DamagedFile(other.to_string()),
                })?;
                if !got {
                    return Ok(0);
                }
                if chunk.channels != *channels || chunk.sample_rate != *sample_rate {
                    return Err(AudioError::DamagedFile(
                        "mid-stream audio format change".into(),
                    ));
                }
                let frames = append_audio_buffer_as_f32(chunk, out_f32)?;
                *current_frame = current_frame.saturating_add(frames as u64);
                let dur = *current_frame as f64 / f64::from(*sample_rate);
                if *current_frame > limits.max_frames || dur > limits.max_duration_secs {
                    return Err(AudioError::LimitsExceeded(
                        "stream exceeded configured frame/duration limit".into(),
                    ));
                }
                Ok(frames)
            }
        }
    }
}

struct ActiveStreamJob {
    decoder: BackendStreamDecoder,
    producer: SpscProducer<f32>,
    stop_flag: Arc<AtomicBool>,
    eof_flag: Arc<AtomicBool>,
    error_flag: Arc<AtomicBool>,
    loop_region: Option<LoopRegion>,
    pending: Vec<f32>,
    pending_offset: usize,
    channels: usize,
}

impl ActiveStreamJob {
    fn pump(&mut self, max_frames_to_push: usize) -> bool {
        if self.stop_flag.load(Ordering::Acquire) {
            return false;
        }
        let ch = self.channels;
        let mut pushed_frames = 0usize;

        while pushed_frames < max_frames_to_push {
            if self.stop_flag.load(Ordering::Acquire) {
                return false;
            }
            let free_frames = (self.producer.capacity() - self.producer.len()) / ch;
            if free_frames == 0 {
                break;
            }

            if self.pending_offset < self.pending.len() {
                let avail = (self.pending.len() - self.pending_offset) / ch;
                let n_frames = avail
                    .min(free_frames)
                    .min(max_frames_to_push - pushed_frames);
                if n_frames == 0 {
                    break;
                }
                let n_samples = n_frames * ch;
                let written = self.producer.push_slice(
                    &self.pending[self.pending_offset..self.pending_offset + n_samples],
                );
                self.pending_offset += written;
                pushed_frames += written / ch;
                if self.pending_offset >= self.pending.len() {
                    self.pending.clear();
                    self.pending_offset = 0;
                }
                continue;
            }

            // Decode another chunk.
            self.pending.clear();
            self.pending_offset = 0;
            let req_frames = if let Some(lr) = self.loop_region {
                let cur = self.decoder.current_frame();
                if cur >= lr.end_frame {
                    if self.decoder.seek_frame(lr.start_frame).is_err() {
                        self.error_flag.store(true, Ordering::Release);
                        return false;
                    }
                    WORKER_CHUNK_FRAMES
                } else {
                    ((lr.end_frame - cur) as usize).min(WORKER_CHUNK_FRAMES)
                }
            } else {
                WORKER_CHUNK_FRAMES
            };

            match self.decoder.read_chunk(req_frames, &mut self.pending) {
                Ok(0) => {
                    if let Some(lr) = self.loop_region {
                        if self.decoder.seek_frame(lr.start_frame).is_err() {
                            self.error_flag.store(true, Ordering::Release);
                            return false;
                        }
                    } else {
                        self.eof_flag.store(true, Ordering::Release);
                        return false;
                    }
                }
                Ok(_) => {
                    // Trim any overshoot beyond loop_region.end_frame for compressed codecs whose
                    // packet boundaries exceed `req_frames`.
                    if let Some(lr) = self.loop_region {
                        let cur = self.decoder.current_frame();
                        if cur > lr.end_frame {
                            let excess = (cur - lr.end_frame) as usize;
                            let keep_samples = self.pending.len().saturating_sub(excess * ch);
                            self.pending.truncate(keep_samples);
                            if self.decoder.seek_frame(lr.start_frame).is_err() {
                                self.error_flag.store(true, Ordering::Release);
                                return false;
                            }
                        }
                    }
                }
                Err(_) => {
                    self.error_flag.store(true, Ordering::Release);
                    return false;
                }
            }
        }
        true
    }
}

enum WorkerMsg {
    Add(Box<ActiveStreamJob>),
    Sync(Sender<()>),
    Shutdown,
}

/// Owns the background disk-streaming worker thread.
pub struct StreamWorker {
    tx: Option<Sender<WorkerMsg>>,
    handle: Option<JoinHandle<()>>,
}

impl Default for StreamWorker {
    fn default() -> Self {
        Self::new()
    }
}

/// How many frames a second of a file has.
pub(crate) fn rate_of(path: &Path, limits: &AudioLimits) -> Result<u32, AudioError> {
    BackendStreamDecoder::open(path, limits).map(|decoder| decoder.sample_rate())
}

impl StreamWorker {
    /// Spawns the background disk-streaming thread.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("game-audio-stream".into())
            .spawn(move || worker_loop(rx))
            .expect("spawn game-audio stream worker thread");
        Self {
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    /// Opens an audio file for disk streaming, validates header/limits synchronously, pre-fills
    /// the lock-free ring buffer, and registers the stream with the background worker thread.
    /// It begins with the frame `start` of the file.
    pub fn open_stream(
        &self,
        path: &Path,
        limits: &AudioLimits,
        loop_region: Option<LoopRegion>,
        start: u64,
    ) -> Result<StreamVoiceSource, AudioError> {
        let mut decoder = BackendStreamDecoder::open(path, limits)?;
        let start = loop_region.map_or(start, |region| region.wrap(start));
        if start > 0 {
            decoder.seek_frame(start)?;
        }
        let sample_rate = decoder.sample_rate();
        let channels = decoder.channels();
        let ch = usize::from(channels);

        let (producer, consumer) = SpscRing::<f32>::new(STREAM_RING_FRAMES * ch).into_split();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let eof_flag = Arc::new(AtomicBool::new(false));
        let error_flag = Arc::new(AtomicBool::new(false));

        let mut job = ActiveStreamJob {
            decoder,
            producer,
            stop_flag: Arc::clone(&stop_flag),
            eof_flag: Arc::clone(&eof_flag),
            error_flag: Arc::clone(&error_flag),
            loop_region,
            pending: Vec::with_capacity(WORKER_CHUNK_FRAMES * ch),
            pending_offset: 0,
            channels: ch,
        };

        // Synchronously pre-fill so playback starts immediately without underrun and any
        // first-packet decode error is surfaced right away.
        let keep_running = job.pump(STREAM_PREFILL_FRAMES);
        if error_flag.load(Ordering::Acquire) {
            return Err(AudioError::DamagedFile(
                "audio stream failed during initial pre-fill decode".into(),
            ));
        }

        if keep_running && let Some(tx) = &self.tx {
            let _ = tx.send(WorkerMsg::Add(Box::new(job)));
        }

        let mut source = StreamVoiceSource {
            consumer,
            stop_flag,
            eof_flag,
            error_flag,
            sample_rate,
            channels,
            loop_region,
            staging: vec![0.0_f32; STREAM_STAGING_FRAMES * ch].into_boxed_slice(),
            valid_frames: 0,
            read_pos: 0.0,
            stream_frame_cursor: start as f64,
        };
        source.refill_window();
        Ok(source)
    }

    /// Blocks until the background worker finishes one full refill pass over all active streams.
    /// Useful in deterministic offline rendering tests so disk I/O keeps up with faster-than-RT renders.
    pub fn sync_pump(&self) {
        if let Some(tx) = &self.tx {
            let (ack_tx, ack_rx) = mpsc::channel();
            if tx.send(WorkerMsg::Sync(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(5));
            }
        }
    }
}

impl Drop for StreamWorker {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(WorkerMsg::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(rx: Receiver<WorkerMsg>) {
    let mut jobs: Vec<ActiveStreamJob> = Vec::new();
    let poll_interval = Duration::from_millis(4);

    loop {
        let msg = if jobs.is_empty() {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(poll_interval) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        let mut sync_ack = None;
        if let Some(m) = msg {
            match m {
                WorkerMsg::Add(job) => jobs.push(*job),
                WorkerMsg::Sync(ack) => sync_ack = Some(ack),
                WorkerMsg::Shutdown => break,
            }
        }

        // Drain any additional queued messages without blocking.
        while let Ok(m) = rx.try_recv() {
            match m {
                WorkerMsg::Add(job) => jobs.push(*job),
                WorkerMsg::Sync(ack) => {
                    if let Some(prev) = sync_ack.replace(ack) {
                        let _ = prev.send(());
                    }
                }
                WorkerMsg::Shutdown => return,
            }
        }

        jobs.retain_mut(|job| job.pump(STREAM_RING_FRAMES));

        if let Some(ack) = sync_ack {
            let _ = ack.send(());
        }
    }
}
