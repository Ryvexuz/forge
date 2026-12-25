//! In-memory audio asset decoding for WAV, FLAC, Ogg Vorbis, and Ogg Opus.
//!
//! - WAV is decoded directly in pure Rust via `mediaio::wav::decode_wav` (U8, I16, I24, I32, F32).
//! - FLAC, Ogg Vorbis, and Ogg Opus are decoded via `mediaio::pipeline::AudioStreamReader` backed
//!   by the workspace's dynamically linked, unmodified LGPL-2.1+ FFmpeg 9.1 royalty-free decoders.
//!
//! All paths enforce [`AudioLimits`] on file size, decoded memory, duration, sample rate, and
//! channel count, and refuse damaged, truncated, empty, or non-finite inputs with clear errors.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{AudioCodec, CodecRegistry};
use mediaio::pipeline::{AudioStreamReader, StreamReaderOptions};
use mediaio::wav::decode_wav;

use crate::error::AudioError;
use crate::limits::AudioLimits;
use crate::resampler::{LoopRegion, SincTable};

/// Maximum number of timeline markers attached to a single sound asset.
pub const MAX_MARKERS_PER_CLIP: usize = 32;

/// Recognized container format detected from file magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFileFormat {
    Wav,
    Flac,
    Ogg,
}

/// Named timeline marker stored on a [`SoundData`] clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerDef {
    /// Stable user-chosen marker identifier reported back by the mixer when crossed.
    pub id: u32,
    /// Exact sample frame index (`0..clip.frames`) where the marker sits.
    pub frame: u64,
    /// Human-readable marker label (e.g. `"footstep_left"`, `"beat_1"`, `"loop_cue"`).
    pub name: String,
}

/// Decoded in-memory PCM audio clip stored as normalized interleaved `f32` samples.
#[derive(Debug, Clone)]
pub struct SoundData {
    /// Interleaved `f32` samples in `[-1.0, 1.0]` (length = `frames * channels`).
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    frames: usize,
    markers: Vec<MarkerDef>,
}

impl SoundData {
    /// Constructs a validated [`SoundData`] from interleaved `f32` samples.
    pub fn from_interleaved_f32(
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
        limits: &AudioLimits,
    ) -> Result<Self, AudioError> {
        limits.check_format(sample_rate, channels)?;
        let ch = usize::from(channels);
        if samples.is_empty() || !samples.len().is_multiple_of(ch) {
            return Err(AudioError::DamagedFile(format!(
                "sample count {} is empty or not a multiple of channel count {channels}",
                samples.len()
            )));
        }
        let frames = samples.len() / ch;
        limits.check_decoded(sample_rate, channels, frames as u64)?;
        if let Some(bad_idx) = samples.iter().position(|s| !s.is_finite()) {
            return Err(AudioError::DamagedFile(format!(
                "non-finite sample at index {bad_idx}"
            )));
        }
        Ok(Self {
            samples,
            sample_rate,
            channels,
            frames,
            markers: Vec::new(),
        })
    }

    /// Attaches a timeline marker at `frame` (must be `< self.frames()`).
    pub fn add_marker(
        &mut self,
        id: u32,
        frame: u64,
        name: impl Into<String>,
    ) -> Result<(), AudioError> {
        if frame >= self.frames as u64 {
            return Err(AudioError::InvalidConfig(format!(
                "marker frame {frame} is outside clip length {}",
                self.frames
            )));
        }
        if self.markers.len() >= MAX_MARKERS_PER_CLIP {
            return Err(AudioError::LimitsExceeded(format!(
                "clip exceeds maximum of {MAX_MARKERS_PER_CLIP} markers"
            )));
        }
        self.markers.push(MarkerDef {
            id,
            frame,
            name: name.into(),
        });
        self.markers.sort_by_key(|m| m.frame);
        Ok(())
    }

    #[must_use]
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.channels
    }

    #[must_use]
    pub const fn frames(&self) -> usize {
        self.frames
    }

    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }

    /// The frame that is heard after this many seconds, for
    /// [`crate::PlayParams::start_offset_frames`].
    #[must_use]
    pub fn frame_at(&self, seconds: f64, looping: Option<LoopRegion>) -> u64 {
        // Less than nothing and no number at all are the beginning.
        let frame = (seconds * f64::from(self.sample_rate)).round() as u64;
        let end = |region: LoopRegion| region.end_frame.min(self.frames as u64);
        let region = looping.and_then(|region| LoopRegion::new(region.start_frame, end(region)));
        region.map_or(frame, |region| region.wrap(frame))
    }

    #[must_use]
    pub fn markers(&self) -> &[MarkerDef] {
        &self.markers
    }

    /// The same sound with `sample_rate` frames in a second, so that lengths in frames of the
    /// engine fit it. With `loops`, its end goes on at its start. This takes a while for long
    /// sounds: do it beside the game.
    #[must_use]
    pub fn at_rate(self: &Arc<Self>, sample_rate: u32, loops: bool) -> Arc<Self> {
        if self.sample_rate == sample_rate || sample_rate == 0 {
            return Arc::clone(self);
        }
        let ratio = f64::from(self.sample_rate) / f64::from(sample_rate);
        let frames = ((self.frames as f64 / ratio).round() as usize).max(1);
        // The end of the loop has to fall on a frame of the new sound.
        let ratio = self.frames as f64 / frames as f64;
        let whole = loops
            .then(|| LoopRegion::new(0, self.frames as u64))
            .flatten();
        let table = SincTable::new();
        let channels = usize::from(self.channels);
        let mut samples = vec![0.0; frames * channels];
        for channel in 0..channels {
            let from: Vec<f32> = (self.samples.iter().skip(channel).step_by(channels))
                .copied()
                .collect();
            let mut to = vec![0.0; frames];
            let (mut cursor, mut looped) = (0.0, loops);
            table.resample_mono_block(
                &from,
                self.frames,
                &mut cursor,
                &mut looped,
                ratio,
                whole,
                &mut to,
            );
            let slots = samples.iter_mut().skip(channel).step_by(channels);
            slots.zip(to).for_each(|(slot, sample)| *slot = sample);
        }
        let last = frames as u64 - 1;
        let markers = self.markers.iter().map(|marker| MarkerDef {
            frame: ((marker.frame as f64 / ratio).round() as u64).min(last),
            ..marker.clone()
        });
        Arc::new(Self {
            samples,
            sample_rate,
            channels: self.channels,
            frames,
            markers: markers.collect(),
        })
    }

    /// Convenience helper wrapping this buffer in an `Arc` for lock-free sharing with the mixer.
    #[must_use]
    pub fn into_shared(self) -> Arc<Self> {
        Arc::new(self)
    }
}

/// Detects the audio container format from the first 12 header bytes.
pub fn detect_format_magic(header: &[u8]) -> Result<AudioFileFormat, AudioError> {
    if header.len() < 4 {
        return Err(AudioError::DamagedFile(
            "audio header truncated (< 4 bytes)".into(),
        ));
    }
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
        return Ok(AudioFileFormat::Wav);
    }
    if &header[0..4] == b"fLaC" {
        return Ok(AudioFileFormat::Flac);
    }
    if &header[0..4] == b"OggS" {
        return Ok(AudioFileFormat::Ogg);
    }
    Err(AudioError::UnsupportedFormat(format!(
        "unrecognized audio header magic {:02X?}",
        &header[..header.len().min(12)]
    )))
}

/// Converts a `mediaio::audio::AudioBuffer` chunk into interleaved `f32` samples appended to `dst`.
/// Rejects unaligned byte buffers and non-finite `F32` samples.
pub(crate) fn append_audio_buffer_as_f32(
    buf: &AudioBuffer,
    dst: &mut Vec<f32>,
) -> Result<usize, AudioError> {
    let bps = buf.format.bytes_per_sample();
    let frame_bytes = usize::from(buf.channels)
        .checked_mul(bps)
        .ok_or_else(|| AudioError::DamagedFile("frame byte size overflow".into()))?;
    if frame_bytes == 0 || !buf.data.len().is_multiple_of(frame_bytes) {
        return Err(AudioError::DamagedFile(format!(
            "decoded chunk of {} bytes is not aligned to {frame_bytes}-byte frames",
            buf.data.len()
        )));
    }
    let frames = buf.data.len() / frame_bytes;
    let total_samples = frames * usize::from(buf.channels);
    dst.reserve(total_samples);

    match buf.format {
        AudioSampleFormat::U8 => {
            for &b in &buf.data {
                dst.push((f32::from(b) - 128.0) / 128.0);
            }
        }
        AudioSampleFormat::I16 => {
            for &chunk in buf.data.as_chunks::<2>().0 {
                let s = i16::from_le_bytes(chunk);
                dst.push(f32::from(s) / 32_768.0);
            }
        }
        AudioSampleFormat::I24 => {
            for &chunk in buf.data.as_chunks::<3>().0 {
                let raw = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]);
                let signed = ((raw << 8) as i32) >> 8;
                dst.push((f64::from(signed) / 8_388_608.0) as f32);
            }
        }
        AudioSampleFormat::I32 => {
            for &chunk in buf.data.as_chunks::<4>().0 {
                let s = i32::from_le_bytes(chunk);
                dst.push((f64::from(s) / 2_147_483_648.0) as f32);
            }
        }
        AudioSampleFormat::F32 => {
            for (idx, &chunk) in buf.data.as_chunks::<4>().0.iter().enumerate() {
                let v = f32::from_le_bytes(chunk);
                if !v.is_finite() {
                    return Err(AudioError::DamagedFile(format!(
                        "non-finite IEEE float sample at index {idx}"
                    )));
                }
                dst.push(v);
            }
        }
    }
    Ok(frames)
}

/// Decodes a WAV file from raw bytes in memory, enforcing `limits`.
pub fn load_wav_bytes(bytes: &[u8], limits: &AudioLimits) -> Result<SoundData, AudioError> {
    limits.check_file_size(bytes.len() as u64)?;
    let _ = detect_format_magic(bytes)?;
    let mediaio_limits = limits.to_mediaio_limits();
    let decoded = decode_wav(bytes, &mediaio_limits).map_err(|e| match e {
        mediaio::wav::WavError::LimitsExceeded(msg) => AudioError::LimitsExceeded(msg),
        other => AudioError::DamagedFile(other.to_string()),
    })?;
    let frames = decoded.frame_count();
    if frames == 0 {
        return Err(AudioError::DamagedFile(
            "WAV contains 0 audio frames".into(),
        ));
    }
    limits.check_decoded(decoded.sample_rate, decoded.channels, frames as u64)?;

    let mut samples = Vec::with_capacity(frames * usize::from(decoded.channels));
    append_audio_buffer_as_f32(&decoded, &mut samples)?;
    Ok(SoundData {
        samples,
        sample_rate: decoded.sample_rate,
        channels: decoded.channels,
        frames,
        markers: Vec::new(),
    })
}

/// Probes a file path on disk (checking existence, regular file, size limit, and magic header).
pub(crate) fn probe_audio_file(
    path: &Path,
    limits: &AudioLimits,
) -> Result<(AudioFileFormat, u64), AudioError> {
    let meta =
        std::fs::metadata(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(AudioError::Io(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let len = meta.len();
    limits.check_file_size(len)?;

    let mut file =
        File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
    let mut header = [0u8; 12];
    let n = file
        .read(&mut header)
        .map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
    let fmt = detect_format_magic(&header[..n])?;
    Ok((fmt, len))
}

/// Decodes an audio file (`WAV`, `FLAC`, `Ogg Vorbis`, or `Ogg Opus`) completely into memory,
/// enforcing `limits` before and during decoding.
pub fn load_file(path: &Path, limits: &AudioLimits) -> Result<SoundData, AudioError> {
    let (format, file_len) = probe_audio_file(path, limits)?;

    if format == AudioFileFormat::Wav {
        let mut bytes = Vec::with_capacity(usize::try_from(file_len).unwrap_or(0));
        let file =
            File::open(path).map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
        // Cap read at max_file_bytes + 1 in case the file grew on disk after stat.
        file.take(limits.max_file_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| AudioError::Io(format!("{}: {e}", path.display())))?;
        return load_wav_bytes(&bytes, limits);
    }

    // FLAC, Ogg Vorbis, Ogg Opus via mediaio's royalty-free LGPL FFmpeg AudioStreamReader.
    let mediaio_limits = limits.to_mediaio_limits();
    let registry = CodecRegistry::royalty_free_only();
    let mut reader = AudioStreamReader::open_with_registry(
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
                "codec `{other}` is not supported for game-audio decoding"
            )));
        }
    }
    limits.check_format(cfg.sample_rate, cfg.channels)?;

    let mut chunk = AudioBuffer {
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        format: cfg.sample_format,
        data: Vec::new(),
    };
    let mut samples: Vec<f32> = Vec::new();
    let mut total_frames: u64 = 0;

    loop {
        let got = reader.read_audio_into(&mut chunk).map_err(|e| match e {
            mediaio::codec::CodecError::LimitsExceeded(msg) => AudioError::LimitsExceeded(msg),
            other => AudioError::DamagedFile(other.to_string()),
        })?;
        if !got {
            break;
        }
        if chunk.channels != cfg.channels || chunk.sample_rate != cfg.sample_rate {
            return Err(AudioError::DamagedFile(format!(
                "mid-stream format change from {} Hz/{} ch to {} Hz/{} ch",
                cfg.sample_rate, cfg.channels, chunk.sample_rate, chunk.channels
            )));
        }
        let chunk_frames = chunk.frame_count() as u64;
        let next_total = total_frames
            .checked_add(chunk_frames)
            .ok_or_else(|| AudioError::LimitsExceeded("decoded frame count overflow".into()))?;
        // Enforce limits BEFORE copying the chunk into memory (decompression bomb defense).
        limits.check_decoded(cfg.sample_rate, cfg.channels, next_total)?;
        append_audio_buffer_as_f32(&chunk, &mut samples)?;
        total_frames = next_total;
    }

    if total_frames == 0 {
        return Err(AudioError::DamagedFile(
            "compressed audio stream decoded 0 frames".into(),
        ));
    }

    let frames = usize::try_from(total_frames)
        .map_err(|_| AudioError::LimitsExceeded("frame count exceeds usize".into()))?;
    Ok(SoundData {
        samples,
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        frames,
        markers: Vec::new(),
    })
}
