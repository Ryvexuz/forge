//! Standard-library-only bit-exact RIFF/WAV encoder and decoder.
//!
//! Format rules (canonical 44-byte header for integer PCM and IEEE float):
//! - Byte offsets 0..4: `b"RIFF"`, 4..8: `u32::to_le_bytes(36 + data_len)`
//! - Byte offsets 8..12: `b"WAVE"`, 12..16: `b"fmt "`, 16..20: `16_u32.to_le_bytes()`
//! - Format tag `1` for integer PCM (`U8`, `I16`, `I24`, `I32`), `3` for IEEE 754 `F32`
//! - Channel count `> 0`, sample rate `> 0`, block align `channels * bytes_per_sample`,
//!   byte rate `sample_rate * block_align`, bits per sample `8 | 16 | 24 | 32`
//! - Data chunk: `b"data"`, 4-byte LE size, followed immediately by tightly interleaved LE samples.
//!
//! For `U8` and `I16` PCM this writes the exact 44-byte layout produced by Python stdlib `wave`.

use std::fmt;

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::limits::DecodeLimits;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WavError {
    TruncatedHeader,
    NotRiffWave,
    RiffSizeMismatch { declared: usize, actual: usize },
    MissingChunk(&'static str),
    InvalidFmtChunk(String),
    UnsupportedFormatTag { tag: u16, bits_per_sample: u16 },
    UnalignedData { data_len: usize, frame_bytes: usize },
    LimitsExceeded(String),
}

impl fmt::Display for WavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader => write!(f, "WAV truncated before 44-byte header"),
            Self::NotRiffWave => write!(f, "not a RIFF/WAVE stream"),
            Self::RiffSizeMismatch { declared, actual } => {
                write!(f, "WAV RIFF size mismatch: declared={declared}, actual={actual}")
            }
            Self::MissingChunk(tag) => write!(f, "WAV missing required `{tag}` chunk"),
            Self::InvalidFmtChunk(msg) => write!(f, "WAV invalid fmt chunk: {msg}"),
            Self::UnsupportedFormatTag { tag, bits_per_sample } => {
                write!(f, "WAV unsupported format tag={tag}, bits={bits_per_sample}")
            }
            Self::UnalignedData { data_len, frame_bytes } => {
                write!(f, "WAV data length {data_len} is not a multiple of frame size {frame_bytes}")
            }
            Self::LimitsExceeded(msg) => write!(f, "WAV DecodeLimits exceeded: {msg}"),
        }
    }
}

impl std::error::Error for WavError {}

/// Encodes mono 16-bit signed PCM samples into a canonical 44-byte header RIFF/WAVE payload.
pub fn encode_pcm16_wav_bytes(sample_rate: u32, mono_samples: &[i16]) -> Vec<u8> {
    encode_pcm16_wav_with_channels(sample_rate, 1, mono_samples)
}

/// Encodes stereo interleaved 16-bit signed PCM samples (`[L0, R0, L1, R1, ...]`)
/// into a canonical 44-byte header RIFF/WAVE payload, truncating an odd trailing sample if needed.
pub fn encode_pcm16_stereo_wav_bytes(sample_rate: u32, stereo_interleaved: &[i16]) -> Vec<u8> {
    encode_pcm16_wav_with_channels(sample_rate, 2, stereo_interleaved)
}

fn encode_pcm16_wav_with_channels(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let aligned_len = if channels > 1 {
        samples.len() - (samples.len() % channels as usize)
    } else {
        samples.len()
    };
    let mut data = Vec::with_capacity(aligned_len * 2);
    for &s in &samples[..aligned_len] {
        data.extend_from_slice(&s.to_le_bytes());
    }
    let buf = AudioBuffer {
        sample_rate,
        channels,
        format: AudioSampleFormat::I16,
        data,
    };
    encode_wav(&buf).expect("valid PCM16 WAV buffer")
}

/// Encodes `buf` into a canonical 44-byte RIFF/WAVE stream preserving every sample bit.
pub fn encode_wav(buf: &AudioBuffer) -> Result<Vec<u8>, WavError> {
    if buf.channels == 0 || buf.sample_rate == 0 {
        return Err(WavError::InvalidFmtChunk(format!(
            "channels={} sample_rate={} must be > 0",
            buf.channels, buf.sample_rate
        )));
    }
    let frame_bytes = (buf.channels as usize) * buf.format.bytes_per_sample();
    if !buf.data.len().is_multiple_of(frame_bytes) {
        return Err(WavError::UnalignedData {
            data_len: buf.data.len(),
            frame_bytes,
        });
    }
    let data_len_u32 = u32::try_from(buf.data.len())
        .map_err(|_| WavError::LimitsExceeded("WAV payload exceeds 4 GiB".into()))?;
    let riff_size = data_len_u32
        .checked_add(36)
        .ok_or_else(|| WavError::LimitsExceeded("WAV RIFF chunk exceeds 4 GiB".into()))?;

    let format_tag: u16 = match buf.format {
        AudioSampleFormat::U8
        | AudioSampleFormat::I16
        | AudioSampleFormat::I24
        | AudioSampleFormat::I32 => 1,
        AudioSampleFormat::F32 => 3,
    };
    let bits = buf.format.bits_per_sample();
    let block_align = frame_bytes as u16;
    let byte_rate = buf
        .sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or_else(|| WavError::InvalidFmtChunk("byte_rate overflow".into()))?;

    let mut out = Vec::with_capacity(44 + buf.data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&buf.channels.to_le_bytes());
    out.extend_from_slice(&buf.sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len_u32.to_le_bytes());
    out.extend_from_slice(&buf.data);
    Ok(out)
}

/// Decodes a RIFF/WAVE buffer, enforcing `limits` before copying sample payloads.
pub fn decode_wav(bytes: &[u8], limits: &DecodeLimits) -> Result<AudioBuffer, WavError> {
    if bytes.len() < 12 {
        return Err(WavError::TruncatedHeader);
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(WavError::NotRiffWave);
    }
    let declared_riff = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let total_expected = declared_riff
        .checked_add(8)
        .ok_or(WavError::RiffSizeMismatch {
            declared: usize::MAX,
            actual: bytes.len(),
        })?;
    if total_expected > bytes.len() {
        return Err(WavError::RiffSizeMismatch {
            declared: total_expected,
            actual: bytes.len(),
        });
    }

    let mut pos = 12_usize;
    let mut parsed_fmt: Option<(u16, u16, u32, u16, AudioSampleFormat)> = None;
    let mut parsed_data: Option<(usize, usize)> = None;

    while pos + 8 <= total_expected {
        let tag = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if pos.checked_add(chunk_len).is_none_or(|end| end > total_expected) {
            return Err(WavError::TruncatedHeader);
        }
        let payload = &bytes[pos..pos + chunk_len];
        if tag == b"fmt " {
            if chunk_len < 16 {
                return Err(WavError::InvalidFmtChunk(format!("fmt length {chunk_len} < 16")));
            }
            if chunk_len > limits.max_bytes || chunk_len > 65_536 {
                return Err(WavError::LimitsExceeded(format!(
                    "fmt chunk size {chunk_len} exceeds safe header cap"
                )));
            }
            let fmt_tag = u16::from_le_bytes([payload[0], payload[1]]);
            let channels = u16::from_le_bytes([payload[2], payload[3]]);
            let sample_rate =
                u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let byte_rate =
                u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
            let block_align = u16::from_le_bytes([payload[12], payload[13]]);
            let bits = u16::from_le_bytes([payload[14], payload[15]]);

            if channels == 0 || sample_rate == 0 {
                return Err(WavError::InvalidFmtChunk(format!(
                    "channels={channels}, sample_rate={sample_rate} must be > 0"
                )));
            }
            let format = match (fmt_tag, bits) {
                (1, 8) => AudioSampleFormat::U8,
                (1, 16) => AudioSampleFormat::I16,
                (1, 24) => AudioSampleFormat::I24,
                (1, 32) => AudioSampleFormat::I32,
                (3, 32) => AudioSampleFormat::F32,
                (0xFFFE, b) if chunk_len >= 40 => {
                    // WAVE_FORMAT_EXTENSIBLE subformat GUID first 2 bytes: 1=PCM, 3=IEEE_FLOAT.
                    let sub_tag = u16::from_le_bytes([payload[24], payload[25]]);
                    match (sub_tag, b) {
                        (1, 8) => AudioSampleFormat::U8,
                        (1, 16) => AudioSampleFormat::I16,
                        (1, 24) => AudioSampleFormat::I24,
                        (1, 32) => AudioSampleFormat::I32,
                        (3, 32) => AudioSampleFormat::F32,
                        _ => {
                            return Err(WavError::UnsupportedFormatTag {
                                tag: sub_tag,
                                bits_per_sample: b,
                            });
                        }
                    }
                }
                _ => {
                    return Err(WavError::UnsupportedFormatTag {
                        tag: fmt_tag,
                        bits_per_sample: bits,
                    });
                }
            };
            let expected_align = channels
                .checked_mul(format.bytes_per_sample() as u16)
                .ok_or_else(|| WavError::InvalidFmtChunk("block_align overflow".into()))?;
            if block_align != expected_align {
                return Err(WavError::InvalidFmtChunk(format!(
                    "block_align={block_align} expected {expected_align}"
                )));
            }
            if let Some(exp_br) = sample_rate.checked_mul(u32::from(block_align))
                && byte_rate != exp_br
            {
                return Err(WavError::InvalidFmtChunk(format!(
                    "byte_rate={byte_rate} expected {exp_br}"
                )));
            }
            parsed_fmt = Some((fmt_tag, channels, sample_rate, block_align, format));
        } else if tag == b"data" && parsed_data.is_none() {
            parsed_data = Some((pos, chunk_len));
        }
        // RIFF chunks are word-aligned (padded to even byte count).
        pos += chunk_len + (chunk_len & 1);
    }

    let (_, channels, sample_rate, block_align, format) =
        parsed_fmt.ok_or(WavError::MissingChunk("fmt "))?;
    let (data_start, data_len) = parsed_data.ok_or(WavError::MissingChunk("data"))?;
    let frame_bytes = block_align as usize;
    if !data_len.is_multiple_of(frame_bytes) {
        return Err(WavError::UnalignedData {
            data_len,
            frame_bytes,
        });
    }
    let frames = (data_len / frame_bytes) as u64;
    limits
        .check_audio(channels, sample_rate, frames, frame_bytes)
        .map_err(WavError::LimitsExceeded)?;

    Ok(AudioBuffer {
        sample_rate,
        channels,
        format,
        data: bytes[data_start..data_start + data_len].to_vec(),
    })
}
