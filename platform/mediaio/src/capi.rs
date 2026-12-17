//! Panic-caught C ABI boundary over `mediaio` PNG, WAV, H.264, codec-backend, and FFmpeg
//! metadata entrypoints.
//!
//! Matches `include/mediaio.h`. Every pointer/length pair is validated before slice construction,
//! all Rust panics across `extern "C"` are caught via `std::panic::catch_unwind`, and named
//! negative error codes are returned.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::codec::{AudioCodec, CodecDirection, CodecId, CodecRegistry, VideoCodec};
use crate::ffmpeg_native::FfmpegNative;
use crate::h264;
use crate::image::{ColorTag, Image, SampleFormat};
use crate::limits::DecodeLimits;
use crate::png::{PngError, decode_png, encode_png};
use crate::wav::{WavError, decode_wav, encode_wav};

pub const MEDIAIO_OK: i32 = 0;
pub const MEDIAIO_ERR_NULL_PTR: i32 = -1;
pub const MEDIAIO_ERR_ZERO_LEN: i32 = -2;
pub const MEDIAIO_ERR_BUFFER_TOO_SMALL: i32 = -3;
pub const MEDIAIO_ERR_INVALID_FORMAT: i32 = -4;
pub const MEDIAIO_ERR_LIMITS_EXCEEDED: i32 = -5;
pub const MEDIAIO_ERR_UNSUPPORTED: i32 = -6;
pub const MEDIAIO_ERR_INTERNAL_PANIC: i32 = -7;

fn write_opt<T: Copy>(ptr: *mut T, val: T) {
    if !ptr.is_null() {
        // SAFETY: caller checked `ptr` alignment/validity per C ABI contract.
        unsafe { *ptr = val };
    }
}

fn expand_to_rgba8(img: &Image) -> Option<Vec<u8>> {
    if img.sample != SampleFormat::U8 {
        return None;
    }
    let px = (img.width as usize).checked_mul(img.height as usize)?;
    let mut out = Vec::with_capacity(px * 4);
    match img.channels {
        1 => {
            for &g in &img.data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        2 => {
            for c in img.data.as_chunks::<2>().0 {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
        }
        3 => {
            for c in img.data.as_chunks::<3>().0 {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        4 => out.extend_from_slice(&img.data),
        _ => return None,
    }
    Some(out)
}

/// Decodes a PNG byte buffer into caller-supplied RGBA8 memory.
///
/// # Safety
/// All non-null input and output pointers must remain valid and non-overlapping for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_png_decode_rgba8(
    png_ptr: *const u8,
    png_len: usize,
    max_width: u32,
    max_height: u32,
    out_rgba: *mut u8,
    out_rgba_cap: usize,
    out_width: *mut u32,
    out_height: *mut u32,
    out_required_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if png_ptr.is_null() || out_rgba.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        if png_len == 0 {
            return MEDIAIO_ERR_ZERO_LEN;
        }
        // SAFETY: `png_ptr` is non-null with `png_len > 0` readable bytes per C ABI contract.
        let bytes = unsafe { slice::from_raw_parts(png_ptr, png_len) };
        let limits = DecodeLimits {
            max_width,
            max_height,
            max_pixels: u64::from(max_width).saturating_mul(u64::from(max_height)),
            max_bytes: out_rgba_cap.max(4096),
            ..DecodeLimits::standard_4k()
        };
        let decoded = match decode_png(bytes, &limits) {
            Ok(img) => img,
            Err(PngError::LimitsExceeded(_)) => return MEDIAIO_ERR_LIMITS_EXCEEDED,
            Err(PngError::InvalidParameter(_)) => return MEDIAIO_ERR_UNSUPPORTED,
            Err(PngError::Decode(_) | PngError::Encode(_)) => return MEDIAIO_ERR_INVALID_FORMAT,
        };
        let Some(rgba) = expand_to_rgba8(&decoded) else {
            return MEDIAIO_ERR_UNSUPPORTED;
        };
        write_opt(out_width, decoded.width);
        write_opt(out_height, decoded.height);
        write_opt(out_required_len, rgba.len());
        if out_rgba_cap < rgba.len() {
            return MEDIAIO_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_rgba` has `out_rgba_cap >= rgba.len()` writable bytes.
        let dst = unsafe { slice::from_raw_parts_mut(out_rgba, out_rgba_cap) };
        dst[..rgba.len()].copy_from_slice(&rgba);
        MEDIAIO_OK
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// Encodes caller RGBA8 pixels as PNG bytes into caller buffer.
///
/// # Safety
/// All non-null pointers must remain valid for the specified lengths/capacities.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_png_encode_rgba8(
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    out_png: *mut u8,
    out_png_cap: usize,
    out_png_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if rgba_ptr.is_null() || out_png.is_null() || out_png_len.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        if rgba_len == 0 || width == 0 || height == 0 {
            return MEDIAIO_ERR_ZERO_LEN;
        }
        // SAFETY: `rgba_ptr` has `rgba_len > 0` readable bytes.
        let data = unsafe { slice::from_raw_parts(rgba_ptr, rgba_len) }.to_vec();
        let Ok(img) = Image::new(width, height, 4, SampleFormat::U8, ColorTag::Srgb, data) else {
            return MEDIAIO_ERR_INVALID_FORMAT;
        };
        let encoded = match encode_png(&img) {
            Ok(b) => b,
            Err(_) => return MEDIAIO_ERR_INVALID_FORMAT,
        };
        write_opt(out_png_len, encoded.len());
        if out_png_cap < encoded.len() {
            return MEDIAIO_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_png` has `out_png_cap >= encoded.len()` writable bytes.
        let dst = unsafe { slice::from_raw_parts_mut(out_png, out_png_cap) };
        dst[..encoded.len()].copy_from_slice(&encoded);
        MEDIAIO_OK
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// Encodes interleaved i16 PCM samples into canonical WAV bytes.
///
/// # Safety
/// `samples_ptr` (when `sample_count > 0`), `out_wav`, and `out_wav_len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_wav_encode_i16(
    samples_ptr: *const i16,
    sample_count: usize,
    sample_rate: u32,
    channels: u16,
    out_wav: *mut u8,
    out_wav_cap: usize,
    out_wav_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if out_wav.is_null() || out_wav_len.is_null() || (sample_count > 0 && samples_ptr.is_null()) {
            return MEDIAIO_ERR_NULL_PTR;
        }
        if sample_rate == 0 || channels == 0 || !sample_count.is_multiple_of(usize::from(channels)) {
            return MEDIAIO_ERR_INVALID_FORMAT;
        }
        let samples = if sample_count == 0 {
            &[]
        } else {
            // SAFETY: non-null validated above for `sample_count` items.
            unsafe { slice::from_raw_parts(samples_ptr, sample_count) }
        };
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let buf = AudioBuffer {
            sample_rate,
            channels,
            format: AudioSampleFormat::I16,
            data: bytes,
        };
        let encoded = match encode_wav(&buf) {
            Ok(w) => w,
            Err(_) => return MEDIAIO_ERR_INVALID_FORMAT,
        };
        write_opt(out_wav_len, encoded.len());
        if out_wav_cap < encoded.len() {
            return MEDIAIO_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_wav` has `out_wav_cap >= encoded.len()` writable bytes.
        let dst = unsafe { slice::from_raw_parts_mut(out_wav, out_wav_cap) };
        dst[..encoded.len()].copy_from_slice(&encoded);
        MEDIAIO_OK
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// Decodes canonical i16 WAV bytes into interleaved `int16_t` samples.
///
/// # Safety
/// Caller pointers must remain valid for the specified counts/capacities.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_wav_decode_i16(
    wav_ptr: *const u8,
    wav_len: usize,
    max_channels: u32,
    max_sample_rate: u32,
    max_frames: u64,
    out_samples: *mut i16,
    out_samples_cap: usize,
    out_sample_rate: *mut u32,
    out_channels: *mut u16,
    out_sample_count: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if wav_ptr.is_null() || out_samples.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        if wav_len == 0 {
            return MEDIAIO_ERR_ZERO_LEN;
        }
        // SAFETY: `wav_ptr` has `wav_len > 0` readable bytes.
        let bytes = unsafe { slice::from_raw_parts(wav_ptr, wav_len) };
        let limits = DecodeLimits {
            max_channels: u16::try_from(max_channels).unwrap_or(u16::MAX),
            max_sample_rate,
            max_frames,
            ..DecodeLimits::standard_4k()
        };
        let audio = match decode_wav(bytes, &limits) {
            Ok(a) => a,
            Err(WavError::LimitsExceeded(_)) => return MEDIAIO_ERR_LIMITS_EXCEEDED,
            Err(WavError::UnsupportedFormatTag { .. }) => return MEDIAIO_ERR_UNSUPPORTED,
            Err(_) => return MEDIAIO_ERR_INVALID_FORMAT,
        };
        if audio.format != AudioSampleFormat::I16 {
            return MEDIAIO_ERR_UNSUPPORTED;
        }
        let sample_count = audio.data.len() / 2;
        write_opt(out_sample_rate, audio.sample_rate);
        write_opt(out_channels, audio.channels);
        write_opt(out_sample_count, sample_count);
        if out_samples_cap < sample_count {
            return MEDIAIO_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_samples` holds `out_samples_cap >= sample_count` aligned `i16` slots.
        let dst = unsafe { slice::from_raw_parts_mut(out_samples, out_samples_cap) };
        for (i, ch) in audio.data.as_chunks::<2>().0.iter().enumerate() {
            dst[i] = i16::from_le_bytes([ch[0], ch[1]]);
        }
        MEDIAIO_OK
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// Writes `"ffmpeg <version>"` UTF-8 + NUL terminator into `out_buf`.
///
/// # Safety
/// `out_buf` and `out_len` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_h264_version(
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if out_buf.is_null() || out_len.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        let Ok((name, ver)) = h264::library_info() else {
            return MEDIAIO_ERR_UNSUPPORTED;
        };
        let s = format!("{name} {ver}");
        let needed = s.len() + 1;
        write_opt(out_len, s.len());
        if out_cap < needed {
            return MEDIAIO_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_buf` has `out_cap >= s.len() + 1` writable bytes.
        let dst = unsafe { slice::from_raw_parts_mut(out_buf, out_cap) };
        dst[..s.len()].copy_from_slice(s.as_bytes());
        dst[s.len()] = 0;
        MEDIAIO_OK
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// `codec_id` values accepted by [`mediaio_codec_backend_info`] (mirrors `include/mediaio.h`).
pub const MEDIAIO_CODEC_AV1: u32 = 1;
pub const MEDIAIO_CODEC_VP9: u32 = 2;
pub const MEDIAIO_CODEC_VP8: u32 = 3;
pub const MEDIAIO_CODEC_FFV1: u32 = 4;
pub const MEDIAIO_CODEC_MJPEG: u32 = 5;
pub const MEDIAIO_CODEC_H264: u32 = 6;
pub const MEDIAIO_CODEC_HEVC: u32 = 7;
pub const MEDIAIO_CODEC_OPUS: u32 = 101;
pub const MEDIAIO_CODEC_FLAC: u32 = 102;
pub const MEDIAIO_CODEC_VORBIS: u32 = 103;
pub const MEDIAIO_CODEC_PCM_S16LE: u32 = 104;
pub const MEDIAIO_CODEC_PCM_F32LE: u32 = 105;
pub const MEDIAIO_CODEC_AAC: u32 = 106;

/// `direction` values accepted by [`mediaio_codec_backend_info`].
pub const MEDIAIO_CODEC_DECODE: u32 = 0;
pub const MEDIAIO_CODEC_ENCODE: u32 = 1;

/// Maps a C ABI `codec_id` to [`CodecId`].
#[must_use]
pub fn codec_id_from_c(codec_id: u32) -> Option<CodecId> {
    Some(match codec_id {
        MEDIAIO_CODEC_AV1 => CodecId::Video(VideoCodec::Av1),
        MEDIAIO_CODEC_VP9 => CodecId::Video(VideoCodec::Vp9),
        MEDIAIO_CODEC_VP8 => CodecId::Video(VideoCodec::Vp8),
        MEDIAIO_CODEC_FFV1 => CodecId::Video(VideoCodec::Ffv1),
        MEDIAIO_CODEC_MJPEG => CodecId::Video(VideoCodec::Mjpeg),
        MEDIAIO_CODEC_H264 => CodecId::Video(VideoCodec::H264),
        MEDIAIO_CODEC_HEVC => CodecId::Video(VideoCodec::Hevc),
        MEDIAIO_CODEC_OPUS => CodecId::Audio(AudioCodec::Opus),
        MEDIAIO_CODEC_FLAC => CodecId::Audio(AudioCodec::Flac),
        MEDIAIO_CODEC_VORBIS => CodecId::Audio(AudioCodec::Vorbis),
        MEDIAIO_CODEC_PCM_S16LE => CodecId::Audio(AudioCodec::PcmS16Le),
        MEDIAIO_CODEC_PCM_F32LE => CodecId::Audio(AudioCodec::PcmF32Le),
        MEDIAIO_CODEC_AAC => CodecId::Audio(AudioCodec::Aac),
        _ => return None,
    })
}

fn direction_from_c(direction: u32) -> Option<CodecDirection> {
    match direction {
        MEDIAIO_CODEC_DECODE => Some(CodecDirection::Decode),
        MEDIAIO_CODEC_ENCODE => Some(CodecDirection::Encode),
        _ => None,
    }
}

/// Writes `s` + NUL into `out_buf`, always reporting the string length (without NUL) in
/// `*out_len`. Caller has checked both pointers are non-null.
fn write_c_string(s: &str, out_buf: *mut u8, out_cap: usize, out_len: *mut usize) -> i32 {
    let needed = s.len() + 1;
    write_opt(out_len, s.len());
    if out_cap < needed {
        return MEDIAIO_ERR_BUFFER_TOO_SMALL;
    }
    // SAFETY: `out_buf` has `out_cap >= needed` writable bytes per the C ABI contract. Only the
    // `needed` bytes actually written are borrowed, so an oversized `out_cap` (e.g. `SIZE_MAX`,
    // beyond `isize::MAX`) never forms an invalid slice.
    let dst = unsafe { slice::from_raw_parts_mut(out_buf, needed) };
    dst[..s.len()].copy_from_slice(s.as_bytes());
    dst[s.len()] = 0;
    MEDIAIO_OK
}

/// Writes `"<backend> <version>"` (e.g. `"nvdec 13.0"`, `"ffmpeg-royalty-free 9.1"`) for the
/// backend [`CodecRegistry::global`] selects for `(codec_id, direction)`, as UTF-8 + NUL.
///
/// Returns `MEDIAIO_ERR_INVALID_FORMAT` for an unknown `codec_id`/`direction`,
/// `MEDIAIO_ERR_UNSUPPORTED` when no backend is available, and
/// `MEDIAIO_ERR_BUFFER_TOO_SMALL` (with `*out_len` set) when `out_cap` is too small.
///
/// # Safety
/// `out_buf` must point to `out_cap` writable bytes and `out_len` to a writable `size_t`.
/// Only the first `*out_len + 1` bytes of `out_buf` are ever touched.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_codec_backend_info(
    codec_id: u32,
    direction: u32,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if out_buf.is_null() || out_len.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        let (Some(codec), Some(dir)) = (codec_id_from_c(codec_id), direction_from_c(direction))
        else {
            return MEDIAIO_ERR_INVALID_FORMAT;
        };
        let Some((backend, version)) = CodecRegistry::global().backend_version(codec, dir) else {
            return MEDIAIO_ERR_UNSUPPORTED;
        };
        write_c_string(&format!("{backend} {version}"), out_buf, out_cap, out_len)
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}

/// Writes the loaded in-process LGPL FFmpeg release and library versions
/// (`"ffmpeg <release> avutil=<v> avcodec=<v> avformat=<v> swscale=<v> swresample=<v>"`)
/// as UTF-8 + NUL.
///
/// Returns `MEDIAIO_ERR_UNSUPPORTED` when the staged FFmpeg libraries cannot be loaded.
///
/// # Safety
/// `out_buf` must point to `out_cap` writable bytes and `out_len` to a writable `size_t`.
/// Only the first `*out_len + 1` bytes of `out_buf` are ever touched.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mediaio_ffmpeg_version(
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if out_buf.is_null() || out_len.is_null() {
            return MEDIAIO_ERR_NULL_PTR;
        }
        let Ok(ff) = FfmpegNative::global() else {
            return MEDIAIO_ERR_UNSUPPORTED;
        };
        let v = &ff.info().versions;
        let s = format!(
            "ffmpeg {} avutil={} avcodec={} avformat={} swscale={} swresample={}",
            ff.release_version(),
            v.avutil,
            v.avcodec,
            v.avformat,
            v.swscale,
            v.swresample
        );
        write_c_string(&s, out_buf, out_cap, out_len)
    }))
    .unwrap_or(MEDIAIO_ERR_INTERNAL_PANIC)
}
