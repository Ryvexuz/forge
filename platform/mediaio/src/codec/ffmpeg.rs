//! `FfmpegRoyaltyFree` codec backend backed by staged LGPL FFmpeg 9.1 (`libavcodec` + `libswscale` + `libswresample`).
//!
//! Strictly handles royalty-free codecs only:
//! - Video decode: `Av1` (`libdav1d`), `Vp9` (`vp9`), `Vp8` (`vp8`), `Ffv1` (`ffv1`), `Mjpeg` (`mjpeg`)
//! - Video encode: `Ffv1` (`ffv1`), `Mjpeg` (`mjpeg`), `Vp9` (`libvpx-vp9`), `Vp8` (`libvpx`), `Av1` (`libsvtav1`)
//! - Audio decode: `Opus` (`opus`), `Flac` (`flac`), `Vorbis` (`vorbis`), `PcmS16Le`, `PcmF32Le`
//! - Audio encode: `Opus` (`libopus`), `Flac` (`flac`), `Vorbis` (`libvorbis`), `PcmS16Le`, `PcmF32Le`
//!
//! Never handles H.264, HEVC, or AAC (those belong exclusively to OS/GPU backends, opt-in Cisco
//! OpenH264, or pre-WP-1b temporary `FfmpegBundledLegacy`).

use std::collections::VecDeque;
use std::ffi::{CString, c_int, c_void};
use std::ptr::{null, null_mut};

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::codec::backends::BackendEntry;
use crate::codec::types::{
    AudioCodec, AudioDecoder, AudioEncoder, AudioStreamConfig, BackendProbe, BackendStatus,
    CodecBackendId, CodecDirection, CodecError, CodecPolicy, EncodedPacket, PacketMeta, VideoCodec,
    VideoDecoder, VideoEncoder, VideoStreamConfig,
};
use crate::ffmpeg_native::{FfmpegNative, ffi};
use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

pub(crate) const BACKEND_ENTRY: BackendEntry = BackendEntry {
    id: CodecBackendId::FfmpegRoyaltyFree,
    name: "ffmpeg-royalty-free",
    probe_video,
    probe_audio,
    create_video_decoder: Some(create_video_decoder),
    create_audio_decoder: Some(create_audio_decoder),
    create_video_encoder: Some(create_video_encoder),
    create_audio_encoder: Some(create_audio_encoder),
};

fn royalty_free_video_decoder_name(codec: VideoCodec) -> Option<&'static str> {
    match codec {
        // Explicit `libdav1d` check: FFmpeg 9.1's built-in `av1` decoder is hwaccel-only.
        VideoCodec::Av1 => Some("libdav1d"),
        VideoCodec::Vp9 => Some("vp9"),
        VideoCodec::Vp8 => Some("vp8"),
        VideoCodec::Ffv1 => Some("ffv1"),
        VideoCodec::Mjpeg => Some("mjpeg"),
        VideoCodec::H264 | VideoCodec::Hevc => None,
    }
}

fn royalty_free_video_encoder_name(codec: VideoCodec) -> Option<&'static str> {
    match codec {
        VideoCodec::Ffv1 => Some("ffv1"),
        VideoCodec::Mjpeg => Some("mjpeg"),
        VideoCodec::Vp9 => Some("libvpx-vp9"),
        VideoCodec::Vp8 => Some("libvpx"),
        VideoCodec::Av1 => Some("libsvtav1"),
        VideoCodec::H264 | VideoCodec::Hevc => None,
    }
}

fn royalty_free_audio_decoder_name(codec: AudioCodec) -> Option<&'static str> {
    match codec {
        AudioCodec::Opus => Some("opus"),
        AudioCodec::Flac => Some("flac"),
        AudioCodec::Vorbis => Some("vorbis"),
        AudioCodec::PcmS16Le => Some("pcm_s16le"),
        AudioCodec::PcmF32Le => Some("pcm_f32le"),
        AudioCodec::Aac => None,
    }
}

fn royalty_free_audio_encoder_name(codec: AudioCodec) -> Option<&'static str> {
    match codec {
        AudioCodec::Opus => Some("libopus"),
        AudioCodec::Flac => Some("flac"),
        AudioCodec::Vorbis => Some("libvorbis"),
        AudioCodec::PcmS16Le => Some("pcm_s16le"),
        AudioCodec::PcmF32Le => Some("pcm_f32le"),
        AudioCodec::Aac => None,
    }
}

fn ffmpeg_version_string(ff: &FfmpegNative) -> String {
    format!("avcodec {}", ff.info().versions.avcodec)
}

pub(crate) fn probe_video(
    codec: VideoCodec,
    direction: CodecDirection,
    _policy: CodecPolicy,
) -> BackendProbe {
    let name_opt = match direction {
        CodecDirection::Decode => royalty_free_video_decoder_name(codec),
        CodecDirection::Encode => royalty_free_video_encoder_name(codec),
    };
    let Some(name) = name_opt else {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            format!("`{codec}` is outside FfmpegRoyaltyFree policy"),
        );
    };
    let ff = match FfmpegNative::global() {
        Ok(ff) => ff,
        Err(e) => {
            return BackendProbe::unavailable(
                BackendStatus::MissingLibrary,
                format!("staged LGPL FFmpeg unavailable: {e}"),
            );
        }
    };
    let present = match direction {
        CodecDirection::Decode => ff.has_decoder(name).unwrap_or(false),
        CodecDirection::Encode => ff.has_encoder(name).unwrap_or(false),
    };
    if present {
        BackendProbe::available(
            false,
            ffmpeg_version_string(ff),
            format!("LGPL FFmpeg software {direction} via `{name}`"),
        )
    } else {
        BackendProbe::unavailable(
            BackendStatus::MissingLibrary,
            format!("FFmpeg {direction} codec `{name}` not present in staged SDK"),
        )
    }
}

pub(crate) fn probe_audio(
    codec: AudioCodec,
    direction: CodecDirection,
    _policy: CodecPolicy,
) -> BackendProbe {
    let name_opt = match direction {
        CodecDirection::Decode => royalty_free_audio_decoder_name(codec),
        CodecDirection::Encode => royalty_free_audio_encoder_name(codec),
    };
    let Some(name) = name_opt else {
        return BackendProbe::unavailable(
            BackendStatus::DisabledByPolicy,
            format!("`{codec}` is outside FfmpegRoyaltyFree policy"),
        );
    };
    let ff = match FfmpegNative::global() {
        Ok(ff) => ff,
        Err(e) => {
            return BackendProbe::unavailable(
                BackendStatus::MissingLibrary,
                format!("staged LGPL FFmpeg unavailable: {e}"),
            );
        }
    };
    let present = match direction {
        CodecDirection::Decode => ff.has_decoder(name).unwrap_or(false),
        CodecDirection::Encode => ff.has_encoder(name).unwrap_or(false),
    };
    if present {
        BackendProbe::available(
            false,
            ffmpeg_version_string(ff),
            format!("LGPL FFmpeg software {direction} via `{name}`"),
        )
    } else {
        BackendProbe::unavailable(
            BackendStatus::MissingLibrary,
            format!("FFmpeg {direction} codec `{name}` not present in staged SDK"),
        )
    }
}

fn create_video_decoder(
    config: &VideoStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn VideoDecoder>, CodecError> {
    let name = royalty_free_video_decoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` is not supported by FfmpegRoyaltyFree",
            config.codec
        ))
    })?;
    let dec = FfmpegVideoDecoder::open(CodecBackendId::FfmpegRoyaltyFree, name, config)?;
    Ok(Box::new(dec))
}

fn create_audio_decoder(
    config: &AudioStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn AudioDecoder>, CodecError> {
    let name = royalty_free_audio_decoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` is not supported by FfmpegRoyaltyFree",
            config.codec
        ))
    })?;
    let dec = FfmpegAudioDecoder::open(CodecBackendId::FfmpegRoyaltyFree, name, config)?;
    Ok(Box::new(dec))
}

fn create_video_encoder(
    config: &VideoStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn VideoEncoder>, CodecError> {
    let name = royalty_free_video_encoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` encode is not supported by FfmpegRoyaltyFree",
            config.codec
        ))
    })?;
    let enc = FfmpegVideoEncoder::open(name, config)?;
    Ok(Box::new(enc))
}

fn create_audio_encoder(
    config: &AudioStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn AudioEncoder>, CodecError> {
    let name = royalty_free_audio_encoder_name(config.codec).ok_or_else(|| {
        CodecError::UnsupportedProfile(format!(
            "`{}` encode is not supported by FfmpegRoyaltyFree",
            config.codec
        ))
    })?;
    let enc = FfmpegAudioEncoder::open(name, config)?;
    Ok(Box::new(enc))
}

unsafe fn set_ctx_extradata(
    ff: &FfmpegNative,
    ctx: *mut ffi::AVCodecContext,
    extradata: &[u8],
    backend: CodecBackendId,
) -> Result<(), CodecError> {
    if extradata.is_empty() {
        return Ok(());
    }
    let size_i32 = c_int::try_from(extradata.len()).map_err(|_| CodecError::BackendFailed {
        backend,
        detail: "extradata length exceeds i32::MAX".into(),
    })?;
    let alloc_len = extradata
        .len()
        .checked_add(ffi::AV_INPUT_BUFFER_PADDING_SIZE)
        .ok_or_else(|| CodecError::BackendFailed {
            backend,
            detail: "extradata length overflow".into(),
        })?;
    // SAFETY: Allocates zeroed padded FFmpeg memory owned by `AVCodecContext` (freed by `avcodec_free_context`).
    let buf = unsafe { (ff.api().av_mallocz)(alloc_len) }.cast::<u8>();
    if buf.is_null() {
        return Err(CodecError::BackendFailed {
            backend,
            detail: "av_mallocz returned null for extradata".into(),
        });
    }
    // SAFETY: `buf` has at least `extradata.len() + AV_INPUT_BUFFER_PADDING_SIZE` writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(extradata.as_ptr(), buf, extradata.len());
        let base = ctx.cast::<u8>();
        ffi::write_at::<*mut u8>(base, ffi::AVCODECCTX_EXTRADATA_OFFSET, buf);
        ffi::write_at::<c_int>(base, ffi::AVCODECCTX_EXTRADATA_SIZE_OFFSET, size_i32);
    }
    Ok(())
}

// ============================================================================
// Video Decoder (shared by `FfmpegRoyaltyFree` and temporary `FfmpegBundledLegacy`)
// ============================================================================

pub(crate) struct FfmpegVideoDecoder {
    backend_id: CodecBackendId,
    ff: &'static FfmpegNative,
    ctx: *mut ffi::AVCodecContext,
    pkt: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
    sws: *mut ffi::SwsContext,
    sws_key: Option<(c_int, c_int, c_int)>,
    limits: DecodeLimits,
    decoded_frames: u64,
}

// SAFETY: `FfmpegVideoDecoder` uniquely owns all FFmpeg context/packet/frame/sws handles.
unsafe impl Send for FfmpegVideoDecoder {}

impl FfmpegVideoDecoder {
    pub(crate) fn open(
        backend_id: CodecBackendId,
        decoder_name: &str,
        config: &VideoStreamConfig,
    ) -> Result<Self, CodecError> {
        if config.width > 0 && config.height > 0 {
            config
                .limits
                .check_dimensions(config.width, config.height, 4)
                .map_err(CodecError::LimitsExceeded)?;
        }
        let ff = FfmpegNative::global().map_err(|e| CodecError::BackendFailed {
            backend: backend_id,
            detail: e.to_string(),
        })?;
        let c_name = CString::new(decoder_name).map_err(|_| CodecError::BackendFailed {
            backend: backend_id,
            detail: "decoder name contains NUL".into(),
        })?;
        // SAFETY: `c_name` is NUL-terminated; returns static `AVCodec` pointer or null.
        let codec = unsafe { (ff.api().avcodec_find_decoder_by_name)(c_name.as_ptr()) };
        if codec.is_null() {
            return Err(CodecError::BackendFailed {
                backend: backend_id,
                detail: format!("FFmpeg decoder `{decoder_name}` not found"),
            });
        }
        // SAFETY: Allocates decoder context, packet, and frame.
        let (ctx, pkt, frame) = unsafe {
            (
                (ff.api().avcodec_alloc_context3)(codec),
                (ff.api().av_packet_alloc)(),
                (ff.api().av_frame_alloc)(),
            )
        };
        if ctx.is_null() || pkt.is_null() || frame.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !frame.is_null() {
                    let mut f = frame;
                    (ff.api().av_frame_free)(&mut f);
                }
                if !pkt.is_null() {
                    let mut p = pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !ctx.is_null() {
                    let mut c = ctx;
                    (ff.api().avcodec_free_context)(&mut c);
                }
            }
            return Err(CodecError::BackendFailed {
                backend: backend_id,
                detail: "failed to allocate FFmpeg decoder objects".into(),
            });
        }

        let dec = Self {
            backend_id,
            ff,
            ctx,
            pkt,
            frame,
            sws: null_mut(),
            sws_key: None,
            limits: config.limits,
            decoded_frames: 0,
        };

        // SAFETY: Configures dimensions and extradata on newly allocated `AVCodecContext`.
        unsafe {
            let base = dec.ctx.cast::<u8>();
            if config.width > 0 && config.height > 0 {
                let w_i32 = c_int::try_from(config.width).map_err(|_| {
                    CodecError::LimitsExceeded("video width exceeds i32::MAX".into())
                })?;
                let h_i32 = c_int::try_from(config.height).map_err(|_| {
                    CodecError::LimitsExceeded("video height exceeds i32::MAX".into())
                })?;
                ffi::write_at::<c_int>(base, ffi::AVCODECCTX_WIDTH_OFFSET, w_i32);
                ffi::write_at::<c_int>(base, ffi::AVCODECCTX_HEIGHT_OFFSET, h_i32);
            }
            set_ctx_extradata(ff, dec.ctx, &config.extradata, backend_id)?;
            let open_rc = (ff.api().avcodec_open2)(dec.ctx, codec, null_mut());
            if open_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend: backend_id,
                    detail: format!(
                        "avcodec_open2({decoder_name}) failed ({open_rc}): {}",
                        ff.strerror(open_rc)
                    ),
                });
            }
        }
        Ok(dec)
    }
}

impl VideoDecoder for FfmpegVideoDecoder {
    fn backend(&self) -> CodecBackendId {
        self.backend_id
    }

    fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError> {
        if pkt.data.len() > self.limits.max_bytes {
            return Err(CodecError::LimitsExceeded(format!(
                "encoded packet {} bytes exceeds DecodeLimits max_bytes {}",
                pkt.data.len(),
                self.limits.max_bytes
            )));
        }
        let size_i32 = c_int::try_from(pkt.data.len()).map_err(|_| {
            CodecError::LimitsExceeded("encoded packet size exceeds i32::MAX".into())
        })?;
        // SAFETY: Populates `self.pkt` and submits it to the opened decoder context.
        let rc = unsafe {
            (self.ff.api().av_packet_unref)(self.pkt);
            let new_rc = (self.ff.api().av_new_packet)(self.pkt, size_i32);
            if new_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: format!(
                        "av_new_packet failed ({new_rc}): {}",
                        self.ff.strerror(new_rc)
                    ),
                });
            }
            let dst: *mut u8 = ffi::read_at(self.pkt.cast::<u8>(), ffi::AVPACKET_DATA_OFFSET);
            if !pkt.data.is_empty() && !dst.is_null() {
                std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), dst, pkt.data.len());
            }
            let base = self.pkt.cast::<u8>();
            ffi::write_at::<i64>(base, ffi::AVPACKET_PTS_OFFSET, pkt.pts);
            ffi::write_at::<i64>(
                base,
                ffi::AVPACKET_DTS_OFFSET,
                pkt.dts.unwrap_or(ffi::AV_NOPTS_VALUE),
            );
            ffi::write_at::<i64>(
                base,
                ffi::AVPACKET_DURATION_OFFSET,
                pkt.duration.unwrap_or(0),
            );
            ffi::write_at::<c_int>(
                base,
                ffi::AVPACKET_FLAGS_OFFSET,
                if pkt.is_keyframe {
                    ffi::AV_PKT_FLAG_KEY
                } else {
                    0
                },
            );
            let send_rc = (self.ff.api().avcodec_send_packet)(self.ctx, self.pkt);
            (self.ff.api().av_packet_unref)(self.pkt);
            send_rc
        };
        if rc < 0 {
            if rc == ffi::AVERROR_EAGAIN {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: "decoder input queue full (drain frames with pull_frame_into first)"
                        .into(),
                });
            }
            return Err(CodecError::InvalidBitstream(format!(
                "avcodec_send_packet failed ({rc}): {}",
                self.ff.strerror(rc)
            )));
        }
        Ok(())
    }

    fn pull_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError> {
        // SAFETY: Receives next decoded frame into `self.frame`.
        let rc = unsafe { (self.ff.api().avcodec_receive_frame)(self.ctx, self.frame) };
        if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
            return Ok(false);
        }
        if rc < 0 {
            return Err(CodecError::InvalidBitstream(format!(
                "avcodec_receive_frame failed ({rc}): {}",
                self.ff.strerror(rc)
            )));
        }

        let copy_res = self.extract_into(out);
        // SAFETY: Always unref decoded frame buffers before returning.
        unsafe { (self.ff.api().av_frame_unref)(self.frame) };
        copy_res?;
        Ok(true)
    }

    fn flush(&mut self) -> Result<(), CodecError> {
        // SAFETY: Passing null packet enters drain mode so callers pull delayed frames.
        let rc = unsafe { (self.ff.api().avcodec_send_packet)(self.ctx, null()) };
        if rc < 0 && rc != ffi::AVERROR_EOF {
            return Err(CodecError::BackendFailed {
                backend: self.backend_id,
                detail: format!(
                    "avcodec_send_packet(flush) failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }
        Ok(())
    }
}

impl FfmpegVideoDecoder {
    fn extract_into(&mut self, out: &mut VideoFrame) -> Result<(), CodecError> {
        if self.decoded_frames >= self.limits.max_frames {
            return Err(CodecError::LimitsExceeded(format!(
                "decoded frame count exceeds DecodeLimits max_frames {}",
                self.limits.max_frames
            )));
        }

        // SAFETY: `self.frame` was just populated by `avcodec_receive_frame`.
        let (w_i32, h_i32, fmt, raw_pts, data, linesize) = unsafe {
            let base = self.frame.cast::<u8>();
            (
                ffi::read_at::<c_int>(base, ffi::AVFRAME_WIDTH_OFFSET),
                ffi::read_at::<c_int>(base, ffi::AVFRAME_HEIGHT_OFFSET),
                ffi::read_at::<c_int>(base, ffi::AVFRAME_FORMAT_OFFSET),
                ffi::read_at::<i64>(base, ffi::AVFRAME_PTS_OFFSET),
                ffi::read_at::<[*mut u8; 8]>(base, ffi::AVFRAME_DATA_OFFSET),
                ffi::read_at::<[c_int; 8]>(base, ffi::AVFRAME_LINESIZE_OFFSET),
            )
        };
        if w_i32 <= 0 || h_i32 <= 0 {
            return Err(CodecError::InvalidBitstream(format!(
                "invalid decoded video dimensions {w_i32}x{h_i32}"
            )));
        }
        let width = w_i32 as u32;
        let height = h_i32 as u32;
        self.limits
            .check_dimensions(width, height, 4)
            .map_err(CodecError::LimitsExceeded)?;

        let w = width as usize;
        let h = height as usize;
        let (cw_u, ch_u) = VideoFrame::chroma_dimensions(width, height);
        let cw = cw_u as usize;
        let ch = ch_u as usize;

        out.width = width;
        out.height = height;
        out.y.resize(w * h, 0);
        out.u.resize(cw * ch, 0);
        out.v.resize(cw * ch, 0);

        if fmt == ffi::AV_PIX_FMT_YUV420P || fmt == ffi::AV_PIX_FMT_YUVJ420P {
            // SAFETY: `data[0..3]` are valid for `w x h` and `cw x ch` until `av_frame_unref`.
            unsafe {
                copy_plane_into_slice(data[0], linesize[0], &mut out.y, w, h, self.backend_id)?;
                copy_plane_into_slice(data[1], linesize[1], &mut out.u, cw, ch, self.backend_id)?;
                copy_plane_into_slice(data[2], linesize[2], &mut out.v, cw, ch, self.backend_id)?;
            }
        } else {
            let key = (w_i32, h_i32, fmt);
            if self.sws_key != Some(key) {
                if !self.sws.is_null() {
                    // SAFETY: Frees previous `SwsContext`.
                    unsafe { (self.ff.api().sws_free_context)(self.sws) };
                    self.sws = null_mut();
                }
                // SAFETY: Creates pixel format converter from `fmt` -> `AV_PIX_FMT_YUV420P`.
                let sws = unsafe {
                    (self.ff.api().sws_get_context)(
                        w_i32,
                        h_i32,
                        fmt,
                        w_i32,
                        h_i32,
                        ffi::AV_PIX_FMT_YUV420P,
                        ffi::SWS_BILINEAR,
                        null_mut(),
                        null_mut(),
                        null(),
                    )
                };
                if sws.is_null() {
                    return Err(CodecError::BackendFailed {
                        backend: self.backend_id,
                        detail: format!(
                            "sws_getContext failed converting pix_fmt={fmt} to YUV420P"
                        ),
                    });
                }
                self.sws = sws;
                self.sws_key = Some(key);
            }
            let src_slices: [*const u8; 4] = [data[0], data[1], data[2], data[3]];
            let src_strides: [c_int; 4] = [linesize[0], linesize[1], linesize[2], linesize[3]];
            let dst_slices: [*mut u8; 4] = [
                out.y.as_mut_ptr(),
                out.u.as_mut_ptr(),
                out.v.as_mut_ptr(),
                null_mut(),
            ];
            let dst_strides: [c_int; 4] = [w_i32, cw as c_int, cw as c_int, 0];
            // SAFETY: Source pointers come from `self.frame`; dest pointers match `out.y/u/v`.
            let scaled = unsafe {
                (self.ff.api().sws_scale)(
                    self.sws,
                    src_slices.as_ptr(),
                    src_strides.as_ptr(),
                    0,
                    h_i32,
                    dst_slices.as_ptr(),
                    dst_strides.as_ptr(),
                )
            };
            if scaled <= 0 {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: format!("sws_scale returned {scaled}"),
                });
            }
        }

        out.pts = if raw_pts == ffi::AV_NOPTS_VALUE {
            self.decoded_frames as i64
        } else {
            raw_pts
        };
        self.decoded_frames += 1;
        Ok(())
    }
}

impl Drop for FfmpegVideoDecoder {
    fn drop(&mut self) {
        // SAFETY: Releases all uniquely owned FFmpeg objects.
        unsafe {
            if !self.sws.is_null() {
                (self.ff.api().sws_free_context)(self.sws);
                self.sws = null_mut();
            }
            if !self.frame.is_null() {
                (self.ff.api().av_frame_free)(&mut self.frame);
            }
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.ctx.is_null() {
                (self.ff.api().avcodec_free_context)(&mut self.ctx);
            }
        }
    }
}

unsafe fn copy_plane_into_slice(
    src_ptr: *const u8,
    src_stride: c_int,
    dst: &mut [u8],
    row_width: usize,
    rows: usize,
    backend: CodecBackendId,
) -> Result<(), CodecError> {
    if src_ptr.is_null() {
        return Err(CodecError::BackendFailed {
            backend,
            detail: "decoded AVFrame plane pointer is null".into(),
        });
    }
    if src_stride >= 0 {
        let stride = src_stride as usize;
        if stride < row_width {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!("decoded AVFrame linesize {src_stride} < row_width {row_width}"),
            });
        }
        for r in 0..rows {
            // SAFETY: `src_ptr.add(r * stride)` is within the allocated AVFrame plane row.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src_ptr.add(r * stride),
                    dst.as_mut_ptr().add(r * row_width),
                    row_width,
                );
            }
        }
    } else {
        let abs_stride = src_stride.unsigned_abs() as usize;
        if abs_stride < row_width {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!(
                    "decoded AVFrame negative linesize {src_stride} magnitude < row_width {row_width}"
                ),
            });
        }
        for r in 0..rows {
            // SAFETY: Negative stride addresses backwards from `src_ptr`.
            unsafe {
                let row_ptr = src_ptr.offset(-(r as isize) * (abs_stride as isize));
                std::ptr::copy_nonoverlapping(
                    row_ptr,
                    dst.as_mut_ptr().add(r * row_width),
                    row_width,
                );
            }
        }
    }
    Ok(())
}

// ============================================================================
// Video Encoder (`FfmpegRoyaltyFree`)
// ============================================================================

pub(crate) struct FfmpegVideoEncoder {
    ff: &'static FfmpegNative,
    ctx: *mut ffi::AVCodecContext,
    frame: *mut ffi::AVFrame,
    pkt: *mut ffi::AVPacket,
    width: u32,
    height: u32,
    extradata: Vec<u8>,
}

// SAFETY: `FfmpegVideoEncoder` uniquely owns `ctx`, `frame`, and `pkt`.
unsafe impl Send for FfmpegVideoEncoder {}

impl FfmpegVideoEncoder {
    fn open(encoder_name: &str, config: &VideoStreamConfig) -> Result<Self, CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        let width = config.width;
        let height = config.height;
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!(
                    "YUV420p video encode requires non-zero even dimensions, got {width}x{height}"
                ),
            });
        }
        let w_i32 = c_int::try_from(width).map_err(|_| CodecError::BackendFailed {
            backend,
            detail: "width exceeds i32::MAX".into(),
        })?;
        let h_i32 = c_int::try_from(height).map_err(|_| CodecError::BackendFailed {
            backend,
            detail: "height exceeds i32::MAX".into(),
        })?;

        let ff = FfmpegNative::global().map_err(|e| CodecError::BackendFailed {
            backend,
            detail: e.to_string(),
        })?;
        let c_name = CString::new(encoder_name).map_err(|_| CodecError::BackendFailed {
            backend,
            detail: "encoder name contains NUL".into(),
        })?;
        // SAFETY: `c_name` is NUL-terminated; returns static `AVCodec` pointer or null.
        let codec = unsafe { (ff.api().avcodec_find_encoder_by_name)(c_name.as_ptr()) };
        if codec.is_null() {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!("FFmpeg encoder `{encoder_name}` not found"),
            });
        }

        // SAFETY: Allocates encoder context, frame, and packet.
        let (ctx, frame, pkt) = unsafe {
            (
                (ff.api().avcodec_alloc_context3)(codec),
                (ff.api().av_frame_alloc)(),
                (ff.api().av_packet_alloc)(),
            )
        };
        if ctx.is_null() || frame.is_null() || pkt.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !pkt.is_null() {
                    let mut p = pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !frame.is_null() {
                    let mut f = frame;
                    (ff.api().av_frame_free)(&mut f);
                }
                if !ctx.is_null() {
                    let mut c = ctx;
                    (ff.api().avcodec_free_context)(&mut c);
                }
            }
            return Err(CodecError::BackendFailed {
                backend,
                detail: "failed to allocate FFmpeg encoder objects".into(),
            });
        }

        let mut enc = Self {
            ff,
            ctx,
            frame,
            pkt,
            width,
            height,
            extradata: Vec::new(),
        };

        let pix_fmt = if config.codec == VideoCodec::Mjpeg {
            ffi::AV_PIX_FMT_YUVJ420P
        } else {
            ffi::AV_PIX_FMT_YUV420P
        };
        let tb = ffi::AVRational {
            num: config.time_base.num.max(1),
            den: config.time_base.den.max(1),
        };
        let fr = config.framerate.map_or(
            ffi::AVRational {
                num: tb.den,
                den: tb.num,
            },
            |r| ffi::AVRational {
                num: r.num.max(1),
                den: r.den.max(1),
            },
        );
        let gop = config
            .gop_size
            .unwrap_or(if config.codec == VideoCodec::Ffv1 {
                1
            } else {
                30
            });

        // SAFETY: Configures encoder context and reusable AVFrame buffers.
        unsafe {
            let base = enc.ctx.cast::<u8>();
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_WIDTH_OFFSET, w_i32);
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_HEIGHT_OFFSET, h_i32);
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_PIX_FMT_OFFSET, pix_fmt);
            ffi::write_at::<ffi::AVRational>(base, ffi::AVCODECCTX_TIME_BASE_OFFSET, tb);
            ffi::write_at::<ffi::AVRational>(base, ffi::AVCODECCTX_FRAMERATE_OFFSET, fr);
            ffi::write_at::<c_int>(
                base,
                ffi::AVCODECCTX_GOP_SIZE_OFFSET,
                c_int::try_from(gop).unwrap_or(30),
            );
            if let Some(kbps) = config.bitrate_kbps {
                ffi::write_at::<i64>(
                    base,
                    ffi::AVCODECCTX_BIT_RATE_OFFSET,
                    i64::from(kbps) * 1000,
                );
            }
            if config.codec != VideoCodec::Mjpeg {
                let flags: c_int = ffi::read_at(base, ffi::AVCODECCTX_FLAGS_OFFSET);
                ffi::write_at::<c_int>(
                    base,
                    ffi::AVCODECCTX_FLAGS_OFFSET,
                    flags | ffi::AV_CODEC_FLAG_GLOBAL_HEADER,
                );
            }
            let _ = (ff.api().av_opt_set)(
                enc.ctx.cast::<c_void>(),
                c"threads".as_ptr(),
                c"1".as_ptr(),
                0,
            );
            let open_rc = (ff.api().avcodec_open2)(enc.ctx, codec, null_mut());
            if open_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "avcodec_open2({encoder_name}) failed ({open_rc}): {}",
                        ff.strerror(open_rc)
                    ),
                });
            }

            let ext_ptr: *const u8 = ffi::read_at(base, ffi::AVCODECCTX_EXTRADATA_OFFSET);
            let ext_sz: c_int = ffi::read_at(base, ffi::AVCODECCTX_EXTRADATA_SIZE_OFFSET);
            if !ext_ptr.is_null() && ext_sz > 0 {
                enc.extradata = std::slice::from_raw_parts(ext_ptr, ext_sz as usize).to_vec();
            }

            let fbase = enc.frame.cast::<u8>();
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_FORMAT_OFFSET, pix_fmt);
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_WIDTH_OFFSET, w_i32);
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_HEIGHT_OFFSET, h_i32);
            let buf_rc = (ff.api().av_frame_get_buffer)(enc.frame, 0);
            if buf_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "av_frame_get_buffer failed ({buf_rc}): {}",
                        ff.strerror(buf_rc)
                    ),
                });
            }
        }
        Ok(enc)
    }
}

impl VideoEncoder for FfmpegVideoEncoder {
    fn backend(&self) -> CodecBackendId {
        CodecBackendId::FfmpegRoyaltyFree
    }

    fn push_frame(&mut self, frame: &VideoFrame) -> Result<(), CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        if frame.width != self.width || frame.height != self.height || !frame.is_valid_layout() {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!(
                    "frame dimension/layout mismatch (expected {}x{}, got {}x{})",
                    self.width, self.height, frame.width, frame.height
                ),
            });
        }

        let w = self.width as usize;
        let h = self.height as usize;
        let (cw_u, ch_u) = VideoFrame::chroma_dimensions(self.width, self.height);
        let cw = cw_u as usize;
        let ch = ch_u as usize;

        // SAFETY: Ensures `self.frame` is writable, copies Y/U/V planes, sets PTS, sends frame.
        unsafe {
            let w_rc = (self.ff.api().av_frame_make_writable)(self.frame);
            if w_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "av_frame_make_writable failed ({w_rc}): {}",
                        self.ff.strerror(w_rc)
                    ),
                });
            }
            let fbase = self.frame.cast::<u8>();
            let data: [*mut u8; 8] = ffi::read_at(fbase, ffi::AVFRAME_DATA_OFFSET);
            let linesize: [c_int; 8] = ffi::read_at(fbase, ffi::AVFRAME_LINESIZE_OFFSET);
            copy_slice_into_plane(data[0], linesize[0], &frame.y, w, h, backend)?;
            copy_slice_into_plane(data[1], linesize[1], &frame.u, cw, ch, backend)?;
            copy_slice_into_plane(data[2], linesize[2], &frame.v, cw, ch, backend)?;
            ffi::write_at::<i64>(fbase, ffi::AVFRAME_PTS_OFFSET, frame.pts);

            let send_rc = (self.ff.api().avcodec_send_frame)(self.ctx, self.frame);
            if send_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "avcodec_send_frame failed ({send_rc}): {}",
                        self.ff.strerror(send_rc)
                    ),
                });
            }
        }
        Ok(())
    }

    fn pull_packet(&mut self, out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        // SAFETY: Receives next encoded packet into `self.pkt`.
        let rc = unsafe { (self.ff.api().avcodec_receive_packet)(self.ctx, self.pkt) };
        if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
            return Ok(None);
        }
        if rc < 0 {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!(
                    "avcodec_receive_packet failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }

        // SAFETY: Copies packet bytes and metadata before unreffing `self.pkt`.
        let meta = unsafe {
            let base = self.pkt.cast::<u8>();
            let pts: i64 = ffi::read_at(base, ffi::AVPACKET_PTS_OFFSET);
            let dts: i64 = ffi::read_at(base, ffi::AVPACKET_DTS_OFFSET);
            let duration: i64 = ffi::read_at(base, ffi::AVPACKET_DURATION_OFFSET);
            let flags: c_int = ffi::read_at(base, ffi::AVPACKET_FLAGS_OFFSET);
            let data_ptr: *const u8 = ffi::read_at(base, ffi::AVPACKET_DATA_OFFSET);
            let size: c_int = ffi::read_at(base, ffi::AVPACKET_SIZE_OFFSET);

            out.clear();
            if size > 0 && !data_ptr.is_null() {
                out.extend_from_slice(std::slice::from_raw_parts(data_ptr, size as usize));
            }
            (self.ff.api().av_packet_unref)(self.pkt);

            PacketMeta {
                pts: if pts == ffi::AV_NOPTS_VALUE { 0 } else { pts },
                dts: (dts != ffi::AV_NOPTS_VALUE).then_some(dts),
                duration: (duration > 0).then_some(duration),
                is_keyframe: (flags & ffi::AV_PKT_FLAG_KEY) != 0,
            }
        };
        Ok(Some(meta))
    }

    fn finish(&mut self) -> Result<(), CodecError> {
        // SAFETY: Passing null frame flushes delayed packets.
        let rc = unsafe { (self.ff.api().avcodec_send_frame)(self.ctx, null()) };
        if rc < 0 && rc != ffi::AVERROR_EOF {
            return Err(CodecError::BackendFailed {
                backend: CodecBackendId::FfmpegRoyaltyFree,
                detail: format!(
                    "avcodec_send_frame(flush) failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }
        Ok(())
    }

    fn extradata(&self) -> &[u8] {
        &self.extradata
    }
}

impl Drop for FfmpegVideoEncoder {
    fn drop(&mut self) {
        // SAFETY: Releases owned FFmpeg objects.
        unsafe {
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.frame.is_null() {
                (self.ff.api().av_frame_free)(&mut self.frame);
            }
            if !self.ctx.is_null() {
                (self.ff.api().avcodec_free_context)(&mut self.ctx);
            }
        }
    }
}

unsafe fn copy_slice_into_plane(
    dst_ptr: *mut u8,
    dst_stride: c_int,
    src_bytes: &[u8],
    row_width: usize,
    rows: usize,
    backend: CodecBackendId,
) -> Result<(), CodecError> {
    if dst_ptr.is_null() || dst_stride < 0 || (dst_stride as usize) < row_width {
        return Err(CodecError::BackendFailed {
            backend,
            detail: format!("invalid AVFrame linesize {dst_stride} for row width {row_width}"),
        });
    }
    let stride = dst_stride as usize;
    for r in 0..rows {
        let src_row = &src_bytes[r * row_width..(r + 1) * row_width];
        // SAFETY: `dst_ptr.add(r * stride)` is within allocated plane memory.
        unsafe {
            std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_ptr.add(r * stride), row_width);
        }
    }
    Ok(())
}

// ============================================================================
// Audio Decoder (shared by `FfmpegRoyaltyFree` and temporary `FfmpegBundledLegacy`)
// ============================================================================

pub(crate) struct FfmpegAudioDecoder {
    backend_id: CodecBackendId,
    ff: &'static FfmpegNative,
    ctx: *mut ffi::AVCodecContext,
    pkt: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
    limits: DecodeLimits,
    decoded_samples: u64,
    fallback_rate: u32,
    fallback_channels: u16,
}

// SAFETY: `FfmpegAudioDecoder` uniquely owns `ctx`, `pkt`, and `frame`.
unsafe impl Send for FfmpegAudioDecoder {}

impl FfmpegAudioDecoder {
    pub(crate) fn open(
        backend_id: CodecBackendId,
        decoder_name: &str,
        config: &AudioStreamConfig,
    ) -> Result<Self, CodecError> {
        if config.channels > 0 && config.sample_rate > 0 {
            config
                .limits
                .check_audio(
                    config.channels,
                    config.sample_rate,
                    1,
                    usize::from(config.channels) * 4,
                )
                .map_err(CodecError::LimitsExceeded)?;
        }
        let ff = FfmpegNative::global().map_err(|e| CodecError::BackendFailed {
            backend: backend_id,
            detail: e.to_string(),
        })?;
        let c_name = CString::new(decoder_name).map_err(|_| CodecError::BackendFailed {
            backend: backend_id,
            detail: "audio decoder name contains NUL".into(),
        })?;
        // SAFETY: `c_name` is NUL-terminated; returns static `AVCodec` pointer or null.
        let codec = unsafe { (ff.api().avcodec_find_decoder_by_name)(c_name.as_ptr()) };
        if codec.is_null() {
            return Err(CodecError::BackendFailed {
                backend: backend_id,
                detail: format!("FFmpeg audio decoder `{decoder_name}` not found"),
            });
        }

        // SAFETY: Allocates audio decoder context, packet, and frame.
        let (ctx, pkt, frame) = unsafe {
            (
                (ff.api().avcodec_alloc_context3)(codec),
                (ff.api().av_packet_alloc)(),
                (ff.api().av_frame_alloc)(),
            )
        };
        if ctx.is_null() || pkt.is_null() || frame.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !frame.is_null() {
                    let mut f = frame;
                    (ff.api().av_frame_free)(&mut f);
                }
                if !pkt.is_null() {
                    let mut p = pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !ctx.is_null() {
                    let mut c = ctx;
                    (ff.api().avcodec_free_context)(&mut c);
                }
            }
            return Err(CodecError::BackendFailed {
                backend: backend_id,
                detail: "failed to allocate FFmpeg audio decoder objects".into(),
            });
        }

        let dec = Self {
            backend_id,
            ff,
            ctx,
            pkt,
            frame,
            limits: config.limits,
            decoded_samples: 0,
            fallback_rate: config.sample_rate,
            fallback_channels: config.channels,
        };

        // SAFETY: Configures sample_rate, ch_layout, and extradata on newly allocated `AVCodecContext`.
        unsafe {
            let base = dec.ctx.cast::<u8>();
            if config.sample_rate > 0 {
                let sr_i32 = c_int::try_from(config.sample_rate).map_err(|_| {
                    CodecError::LimitsExceeded("sample_rate exceeds i32::MAX".into())
                })?;
                ffi::write_at::<c_int>(base, ffi::AVCODECCTX_SAMPLE_RATE_OFFSET, sr_i32);
            }
            if config.channels > 0 {
                let ch_ptr = base
                    .add(ffi::AVCODECCTX_CH_LAYOUT_OFFSET)
                    .cast::<ffi::AVChannelLayout>();
                (ff.api().av_channel_layout_default)(ch_ptr, c_int::from(config.channels));
            }
            set_ctx_extradata(ff, dec.ctx, &config.extradata, backend_id)?;
            let open_rc = (ff.api().avcodec_open2)(dec.ctx, codec, null_mut());
            if open_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend: backend_id,
                    detail: format!(
                        "avcodec_open2({decoder_name}) failed ({open_rc}): {}",
                        ff.strerror(open_rc)
                    ),
                });
            }
        }
        Ok(dec)
    }
}

impl AudioDecoder for FfmpegAudioDecoder {
    fn backend(&self) -> CodecBackendId {
        self.backend_id
    }

    fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError> {
        if pkt.data.len() > self.limits.max_bytes {
            return Err(CodecError::LimitsExceeded(format!(
                "audio packet {} bytes exceeds DecodeLimits max_bytes {}",
                pkt.data.len(),
                self.limits.max_bytes
            )));
        }
        let size_i32 = c_int::try_from(pkt.data.len()).map_err(|_| {
            CodecError::LimitsExceeded("audio packet length exceeds i32::MAX".into())
        })?;
        // SAFETY: Populates `self.pkt` and submits it to the opened audio decoder.
        let rc = unsafe {
            (self.ff.api().av_packet_unref)(self.pkt);
            let new_rc = (self.ff.api().av_new_packet)(self.pkt, size_i32);
            if new_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: format!(
                        "av_new_packet failed ({new_rc}): {}",
                        self.ff.strerror(new_rc)
                    ),
                });
            }
            let dst: *mut u8 = ffi::read_at(self.pkt.cast::<u8>(), ffi::AVPACKET_DATA_OFFSET);
            if !pkt.data.is_empty() && !dst.is_null() {
                std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), dst, pkt.data.len());
            }
            let base = self.pkt.cast::<u8>();
            ffi::write_at::<i64>(base, ffi::AVPACKET_PTS_OFFSET, pkt.pts);
            ffi::write_at::<i64>(
                base,
                ffi::AVPACKET_DTS_OFFSET,
                pkt.dts.unwrap_or(ffi::AV_NOPTS_VALUE),
            );
            ffi::write_at::<i64>(
                base,
                ffi::AVPACKET_DURATION_OFFSET,
                pkt.duration.unwrap_or(0),
            );
            let send_rc = (self.ff.api().avcodec_send_packet)(self.ctx, self.pkt);
            (self.ff.api().av_packet_unref)(self.pkt);
            send_rc
        };
        if rc < 0 {
            return Err(CodecError::InvalidBitstream(format!(
                "avcodec_send_packet(audio) failed ({rc}): {}",
                self.ff.strerror(rc)
            )));
        }
        Ok(())
    }

    fn pull_audio(&mut self, out: &mut AudioBuffer) -> Result<bool, CodecError> {
        // SAFETY: Receives next decoded audio frame into `self.frame`.
        let rc = unsafe { (self.ff.api().avcodec_receive_frame)(self.ctx, self.frame) };
        if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
            return Ok(false);
        }
        if rc < 0 {
            return Err(CodecError::InvalidBitstream(format!(
                "avcodec_receive_frame(audio) failed ({rc}): {}",
                self.ff.strerror(rc)
            )));
        }

        let res = self.extract_audio_into(out);
        // SAFETY: Always unref decoded frame buffers before returning.
        unsafe { (self.ff.api().av_frame_unref)(self.frame) };
        res?;
        Ok(true)
    }

    fn flush(&mut self) -> Result<(), CodecError> {
        // SAFETY: Passing null packet flushes delayed audio frames.
        let rc = unsafe { (self.ff.api().avcodec_send_packet)(self.ctx, null()) };
        if rc < 0 && rc != ffi::AVERROR_EOF {
            return Err(CodecError::BackendFailed {
                backend: self.backend_id,
                detail: format!(
                    "avcodec_send_packet(audio flush) failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }
        Ok(())
    }
}

impl FfmpegAudioDecoder {
    fn extract_audio_into(&mut self, out: &mut AudioBuffer) -> Result<(), CodecError> {
        // SAFETY: `self.frame` was populated by `avcodec_receive_frame`.
        let (nb_samples_i32, fmt, raw_sr, raw_ch, ext_data, data) = unsafe {
            let base = self.frame.cast::<u8>();
            (
                ffi::read_at::<c_int>(base, ffi::AVFRAME_NB_SAMPLES_OFFSET),
                ffi::read_at::<c_int>(base, ffi::AVFRAME_FORMAT_OFFSET),
                ffi::read_at::<c_int>(base, ffi::AVFRAME_SAMPLE_RATE_OFFSET),
                ffi::read_at::<c_int>(
                    base,
                    ffi::AVFRAME_CH_LAYOUT_OFFSET + ffi::AVCHLAYOUT_NB_CHANNELS_OFFSET,
                ),
                ffi::read_at::<*const *mut u8>(base, ffi::AVFRAME_EXTENDED_DATA_OFFSET),
                ffi::read_at::<[*mut u8; 8]>(base, ffi::AVFRAME_DATA_OFFSET),
            )
        };
        if nb_samples_i32 <= 0 {
            return Err(CodecError::InvalidBitstream(format!(
                "invalid decoded audio nb_samples={nb_samples_i32}"
            )));
        }
        let sample_rate = u32::try_from(raw_sr)
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(self.fallback_rate);
        let channels = u16::try_from(raw_ch)
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(self.fallback_channels);
        let nb_samples = nb_samples_i32 as usize;

        let out_fmt = match fmt {
            ffi::AV_SAMPLE_FMT_U8 | ffi::AV_SAMPLE_FMT_U8P => AudioSampleFormat::U8,
            ffi::AV_SAMPLE_FMT_S16 | ffi::AV_SAMPLE_FMT_S16P => AudioSampleFormat::I16,
            ffi::AV_SAMPLE_FMT_S32 | ffi::AV_SAMPLE_FMT_S32P => AudioSampleFormat::I32,
            ffi::AV_SAMPLE_FMT_FLT
            | ffi::AV_SAMPLE_FMT_FLTP
            | ffi::AV_SAMPLE_FMT_DBL
            | ffi::AV_SAMPLE_FMT_DBLP => AudioSampleFormat::F32,
            other => {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: format!("unsupported decoded AVSampleFormat={other}"),
                });
            }
        };

        let bytes_per_sample = out_fmt.bytes_per_sample();
        let bytes_per_frame = usize::from(channels) * bytes_per_sample;
        let new_total = self.decoded_samples.saturating_add(nb_samples as u64);
        self.limits
            .check_audio(channels, sample_rate, new_total, bytes_per_frame)
            .map_err(CodecError::LimitsExceeded)?;

        let out_len = nb_samples
            .checked_mul(bytes_per_frame)
            .ok_or_else(|| CodecError::LimitsExceeded("audio buffer length overflow".into()))?;
        out.sample_rate = sample_rate;
        out.channels = channels;
        out.format = out_fmt;
        out.data.clear();
        out.data.reserve(out_len);

        let ch_count = usize::from(channels);
        let plane_ptr = |ch: usize| -> Result<*const u8, CodecError> {
            let p = if !ext_data.is_null() {
                // SAFETY: `extended_data` has at least `channels` plane pointers for planar formats.
                unsafe { *ext_data.add(ch) }
            } else if ch < 8 {
                data[ch]
            } else {
                null_mut()
            };
            if p.is_null() {
                return Err(CodecError::BackendFailed {
                    backend: self.backend_id,
                    detail: format!("decoded audio plane {ch} is null"),
                });
            }
            Ok(p.cast_const())
        };

        // SAFETY: Plane pointers remain valid until `av_frame_unref` after this method returns.
        unsafe {
            match fmt {
                ffi::AV_SAMPLE_FMT_U8
                | ffi::AV_SAMPLE_FMT_S16
                | ffi::AV_SAMPLE_FMT_S32
                | ffi::AV_SAMPLE_FMT_FLT => {
                    let src = plane_ptr(0)?;
                    out.data
                        .extend_from_slice(std::slice::from_raw_parts(src, out_len));
                }
                ffi::AV_SAMPLE_FMT_DBL => {
                    let src = plane_ptr(0)?;
                    let raw = std::slice::from_raw_parts(src, nb_samples * ch_count * 8);
                    for &chunk in raw.as_chunks::<8>().0 {
                        let v = f64::from_ne_bytes(chunk) as f32;
                        out.data.extend_from_slice(&v.to_le_bytes());
                    }
                }
                ffi::AV_SAMPLE_FMT_U8P => {
                    let planes: Vec<&[u8]> = (0..ch_count)
                        .map(|c| Ok(std::slice::from_raw_parts(plane_ptr(c)?, nb_samples)))
                        .collect::<Result<_, CodecError>>()?;
                    for s in 0..nb_samples {
                        for p in &planes {
                            out.data.push(p[s]);
                        }
                    }
                }
                ffi::AV_SAMPLE_FMT_S16P => {
                    let planes: Vec<&[u8]> = (0..ch_count)
                        .map(|c| Ok(std::slice::from_raw_parts(plane_ptr(c)?, nb_samples * 2)))
                        .collect::<Result<_, CodecError>>()?;
                    for s in 0..nb_samples {
                        let off = s * 2;
                        for p in &planes {
                            out.data.extend_from_slice(&p[off..off + 2]);
                        }
                    }
                }
                ffi::AV_SAMPLE_FMT_S32P | ffi::AV_SAMPLE_FMT_FLTP => {
                    let planes: Vec<&[u8]> = (0..ch_count)
                        .map(|c| Ok(std::slice::from_raw_parts(plane_ptr(c)?, nb_samples * 4)))
                        .collect::<Result<_, CodecError>>()?;
                    for s in 0..nb_samples {
                        let off = s * 4;
                        for p in &planes {
                            out.data.extend_from_slice(&p[off..off + 4]);
                        }
                    }
                }
                ffi::AV_SAMPLE_FMT_DBLP => {
                    let planes: Vec<&[u8]> = (0..ch_count)
                        .map(|c| Ok(std::slice::from_raw_parts(plane_ptr(c)?, nb_samples * 8)))
                        .collect::<Result<_, CodecError>>()?;
                    for s in 0..nb_samples {
                        let off = s * 8;
                        for p in &planes {
                            let v = f64::from_ne_bytes(p[off..off + 8].try_into().unwrap()) as f32;
                            out.data.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                }
                _ => unreachable!("handled above"),
            }
        }

        self.decoded_samples = new_total;
        Ok(())
    }
}

impl Drop for FfmpegAudioDecoder {
    fn drop(&mut self) {
        // SAFETY: Releases owned FFmpeg objects.
        unsafe {
            if !self.frame.is_null() {
                (self.ff.api().av_frame_free)(&mut self.frame);
            }
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.ctx.is_null() {
                (self.ff.api().avcodec_free_context)(&mut self.ctx);
            }
        }
    }
}

// ============================================================================
// Audio Encoder (`FfmpegRoyaltyFree`)
// ============================================================================

pub(crate) struct FfmpegAudioEncoder {
    ff: &'static FfmpegNative,
    ctx: *mut ffi::AVCodecContext,
    frame: *mut ffi::AVFrame,
    pkt: *mut ffi::AVPacket,
    sample_rate: u32,
    channels: u16,
    enc_av_fmt: c_int,
    fifo_fmt: AudioSampleFormat,
    frame_size: usize,
    fifo: Vec<u8>,
    pending_packets: VecDeque<(Vec<u8>, PacketMeta)>,
    next_pts: i64,
    extradata: Vec<u8>,
}

// SAFETY: `FfmpegAudioEncoder` uniquely owns `ctx`, `frame`, and `pkt`.
unsafe impl Send for FfmpegAudioEncoder {}

fn choose_encoder_sample_fmt(
    ff: &FfmpegNative,
    ctx: *const ffi::AVCodecContext,
    codec: *const ffi::AVCodec,
    preferred: AudioSampleFormat,
) -> (c_int, AudioSampleFormat) {
    let mut cfg_ptr: *const c_void = null();
    let mut num_cfgs: c_int = 0;
    // SAFETY: Queries FFmpeg 9.1 supported sample formats list for `codec`.
    let rc = unsafe {
        (ff.api().avcodec_get_supported_config)(
            ctx,
            codec,
            ffi::AV_CODEC_CONFIG_SAMPLE_FORMAT,
            0,
            &mut cfg_ptr,
            &mut num_cfgs,
        )
    };
    let supported: Vec<c_int> = if rc >= 0 && !cfg_ptr.is_null() && num_cfgs > 0 {
        // SAFETY: `cfg_ptr` points to `num_cfgs` `c_int` (`enum AVSampleFormat`) elements.
        unsafe { std::slice::from_raw_parts(cfg_ptr.cast::<c_int>(), num_cfgs as usize) }.to_vec()
    } else {
        Vec::new()
    };

    let candidates: &[(c_int, AudioSampleFormat)] = match preferred {
        AudioSampleFormat::F32 => &[
            (ffi::AV_SAMPLE_FMT_FLT, AudioSampleFormat::F32),
            (ffi::AV_SAMPLE_FMT_FLTP, AudioSampleFormat::F32),
            (ffi::AV_SAMPLE_FMT_S16, AudioSampleFormat::I16),
            (ffi::AV_SAMPLE_FMT_S16P, AudioSampleFormat::I16),
            (ffi::AV_SAMPLE_FMT_S32, AudioSampleFormat::I32),
            (ffi::AV_SAMPLE_FMT_S32P, AudioSampleFormat::I32),
        ],
        AudioSampleFormat::I32 => &[
            (ffi::AV_SAMPLE_FMT_S32, AudioSampleFormat::I32),
            (ffi::AV_SAMPLE_FMT_S32P, AudioSampleFormat::I32),
            (ffi::AV_SAMPLE_FMT_S16, AudioSampleFormat::I16),
            (ffi::AV_SAMPLE_FMT_FLT, AudioSampleFormat::F32),
            (ffi::AV_SAMPLE_FMT_FLTP, AudioSampleFormat::F32),
        ],
        _ => &[
            (ffi::AV_SAMPLE_FMT_S16, AudioSampleFormat::I16),
            (ffi::AV_SAMPLE_FMT_S16P, AudioSampleFormat::I16),
            (ffi::AV_SAMPLE_FMT_FLT, AudioSampleFormat::F32),
            (ffi::AV_SAMPLE_FMT_FLTP, AudioSampleFormat::F32),
            (ffi::AV_SAMPLE_FMT_S32, AudioSampleFormat::I32),
            (ffi::AV_SAMPLE_FMT_S32P, AudioSampleFormat::I32),
        ],
    };

    if supported.is_empty() {
        return candidates[0];
    }
    for &(av_fmt, host_fmt) in candidates {
        if supported.contains(&av_fmt) {
            return (av_fmt, host_fmt);
        }
    }
    (supported[0], AudioSampleFormat::I16)
}

impl FfmpegAudioEncoder {
    fn open(encoder_name: &str, config: &AudioStreamConfig) -> Result<Self, CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        if config.sample_rate == 0 || config.channels == 0 {
            return Err(CodecError::BackendFailed {
                backend,
                detail: "audio encode requires sample_rate > 0 and channels > 0".into(),
            });
        }
        let sr_i32 =
            c_int::try_from(config.sample_rate).map_err(|_| CodecError::BackendFailed {
                backend,
                detail: "sample_rate exceeds i32::MAX".into(),
            })?;
        let ff = FfmpegNative::global().map_err(|e| CodecError::BackendFailed {
            backend,
            detail: e.to_string(),
        })?;
        let c_name = CString::new(encoder_name).map_err(|_| CodecError::BackendFailed {
            backend,
            detail: "audio encoder name contains NUL".into(),
        })?;
        // SAFETY: `c_name` is NUL-terminated; returns static `AVCodec` pointer or null.
        let codec = unsafe { (ff.api().avcodec_find_encoder_by_name)(c_name.as_ptr()) };
        if codec.is_null() {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!("FFmpeg audio encoder `{encoder_name}` not found"),
            });
        }

        // SAFETY: Allocates audio encoder context, frame, and packet.
        let (ctx, frame, pkt) = unsafe {
            (
                (ff.api().avcodec_alloc_context3)(codec),
                (ff.api().av_frame_alloc)(),
                (ff.api().av_packet_alloc)(),
            )
        };
        if ctx.is_null() || frame.is_null() || pkt.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !pkt.is_null() {
                    let mut p = pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !frame.is_null() {
                    let mut f = frame;
                    (ff.api().av_frame_free)(&mut f);
                }
                if !ctx.is_null() {
                    let mut c = ctx;
                    (ff.api().avcodec_free_context)(&mut c);
                }
            }
            return Err(CodecError::BackendFailed {
                backend,
                detail: "failed to allocate FFmpeg audio encoder objects".into(),
            });
        }

        let (enc_av_fmt, fifo_fmt) =
            choose_encoder_sample_fmt(ff, ctx, codec, config.sample_format);

        let mut enc = Self {
            ff,
            ctx,
            frame,
            pkt,
            sample_rate: config.sample_rate,
            channels: config.channels,
            enc_av_fmt,
            fifo_fmt,
            frame_size: 0,
            fifo: Vec::new(),
            pending_packets: VecDeque::new(),
            next_pts: 0,
            extradata: Vec::new(),
        };

        // SAFETY: Configures audio encoder context and opens encoder.
        unsafe {
            let base = enc.ctx.cast::<u8>();
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_SAMPLE_RATE_OFFSET, sr_i32);
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_SAMPLE_FMT_OFFSET, enc_av_fmt);
            ffi::write_at::<ffi::AVRational>(
                base,
                ffi::AVCODECCTX_TIME_BASE_OFFSET,
                ffi::AVRational {
                    num: 1,
                    den: sr_i32,
                },
            );
            let ch_ptr = base
                .add(ffi::AVCODECCTX_CH_LAYOUT_OFFSET)
                .cast::<ffi::AVChannelLayout>();
            (ff.api().av_channel_layout_default)(ch_ptr, c_int::from(config.channels));
            if let Some(kbps) = config.bitrate_kbps {
                ffi::write_at::<i64>(
                    base,
                    ffi::AVCODECCTX_BIT_RATE_OFFSET,
                    i64::from(kbps) * 1000,
                );
            }
            if matches!(
                config.codec,
                AudioCodec::Flac | AudioCodec::Opus | AudioCodec::Vorbis
            ) {
                let flags: c_int = ffi::read_at(base, ffi::AVCODECCTX_FLAGS_OFFSET);
                ffi::write_at::<c_int>(
                    base,
                    ffi::AVCODECCTX_FLAGS_OFFSET,
                    flags | ffi::AV_CODEC_FLAG_GLOBAL_HEADER,
                );
            }
            let open_rc = (ff.api().avcodec_open2)(enc.ctx, codec, null_mut());
            if open_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "avcodec_open2({encoder_name}) failed ({open_rc}): {}",
                        ff.strerror(open_rc)
                    ),
                });
            }

            let fs: c_int = ffi::read_at(base, ffi::AVCODECCTX_FRAME_SIZE_OFFSET);
            enc.frame_size = usize::try_from(fs).unwrap_or(0);

            let ext_ptr: *const u8 = ffi::read_at(base, ffi::AVCODECCTX_EXTRADATA_OFFSET);
            let ext_sz: c_int = ffi::read_at(base, ffi::AVCODECCTX_EXTRADATA_SIZE_OFFSET);
            if !ext_ptr.is_null() && ext_sz > 0 {
                enc.extradata = std::slice::from_raw_parts(ext_ptr, ext_sz as usize).to_vec();
            }
        }
        Ok(enc)
    }

    fn send_fifo_chunk(&mut self, nb_samples: usize) -> Result<(), CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        let ch_count = usize::from(self.channels);
        let bps = self.fifo_fmt.bytes_per_sample();
        let byte_len = nb_samples * ch_count * bps;
        let samples_i32 = c_int::try_from(nb_samples).map_err(|_| CodecError::BackendFailed {
            backend,
            detail: "audio chunk sample count exceeds i32::MAX".into(),
        })?;

        // SAFETY: Allocates writable `AVFrame` matching encoder layout, fills samples, sends to encoder.
        unsafe {
            (self.ff.api().av_frame_unref)(self.frame);
            let fbase = self.frame.cast::<u8>();
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_NB_SAMPLES_OFFSET, samples_i32);
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_FORMAT_OFFSET, self.enc_av_fmt);
            ffi::write_at::<c_int>(
                fbase,
                ffi::AVFRAME_SAMPLE_RATE_OFFSET,
                self.sample_rate as c_int,
            );
            let dst_ch = fbase
                .add(ffi::AVFRAME_CH_LAYOUT_OFFSET)
                .cast::<ffi::AVChannelLayout>();
            let src_ch = self
                .ctx
                .cast::<u8>()
                .add(ffi::AVCODECCTX_CH_LAYOUT_OFFSET)
                .cast::<ffi::AVChannelLayout>();
            let copy_rc = (self.ff.api().av_channel_layout_copy)(dst_ch, src_ch);
            if copy_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "av_channel_layout_copy failed ({copy_rc}): {}",
                        self.ff.strerror(copy_rc)
                    ),
                });
            }
            let buf_rc = (self.ff.api().av_frame_get_buffer)(self.frame, 0);
            if buf_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "av_frame_get_buffer(audio) failed ({buf_rc}): {}",
                        self.ff.strerror(buf_rc)
                    ),
                });
            }

            let ext_data: *const *mut u8 = ffi::read_at(fbase, ffi::AVFRAME_EXTENDED_DATA_OFFSET);
            let data: [*mut u8; 8] = ffi::read_at(fbase, ffi::AVFRAME_DATA_OFFSET);
            let chunk = &self.fifo[..byte_len];
            let is_planar = matches!(
                self.enc_av_fmt,
                ffi::AV_SAMPLE_FMT_U8P
                    | ffi::AV_SAMPLE_FMT_S16P
                    | ffi::AV_SAMPLE_FMT_S32P
                    | ffi::AV_SAMPLE_FMT_FLTP
                    | ffi::AV_SAMPLE_FMT_DBLP
            );
            if !is_planar {
                let dst = if !ext_data.is_null() {
                    *ext_data
                } else {
                    data[0]
                };
                std::ptr::copy_nonoverlapping(chunk.as_ptr(), dst, byte_len);
            } else {
                for (ch, &plane_slot) in data.iter().enumerate().take(ch_count) {
                    let dst = if !ext_data.is_null() {
                        *ext_data.add(ch)
                    } else {
                        plane_slot
                    };
                    let plane = std::slice::from_raw_parts_mut(dst, nb_samples * bps);
                    for s in 0..nb_samples {
                        let src_off = (s * ch_count + ch) * bps;
                        let dst_off = s * bps;
                        plane[dst_off..dst_off + bps]
                            .copy_from_slice(&chunk[src_off..src_off + bps]);
                    }
                }
            }

            ffi::write_at::<i64>(fbase, ffi::AVFRAME_PTS_OFFSET, self.next_pts);
            let mut send_rc = (self.ff.api().avcodec_send_frame)(self.ctx, self.frame);
            if send_rc == ffi::AVERROR_EAGAIN {
                self.drain_to_pending()?;
                send_rc = (self.ff.api().avcodec_send_frame)(self.ctx, self.frame);
            }
            (self.ff.api().av_frame_unref)(self.frame);
            if send_rc < 0 {
                return Err(CodecError::BackendFailed {
                    backend,
                    detail: format!(
                        "avcodec_send_frame(audio) failed ({send_rc}): {}",
                        self.ff.strerror(send_rc)
                    ),
                });
            }
        }

        self.drain_to_pending()?;
        self.fifo.drain(..byte_len);
        self.next_pts += nb_samples as i64;
        Ok(())
    }

    fn receive_raw_packet(&mut self, out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        // SAFETY: Receives next encoded audio packet into `self.pkt`.
        let rc = unsafe { (self.ff.api().avcodec_receive_packet)(self.ctx, self.pkt) };
        if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
            return Ok(None);
        }
        if rc < 0 {
            return Err(CodecError::BackendFailed {
                backend,
                detail: format!(
                    "avcodec_receive_packet(audio) failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }

        // SAFETY: Copies packet bytes and metadata, then unrefs `self.pkt`.
        let meta = unsafe {
            let base = self.pkt.cast::<u8>();
            let pts: i64 = ffi::read_at(base, ffi::AVPACKET_PTS_OFFSET);
            let dts: i64 = ffi::read_at(base, ffi::AVPACKET_DTS_OFFSET);
            let duration: i64 = ffi::read_at(base, ffi::AVPACKET_DURATION_OFFSET);
            let flags: c_int = ffi::read_at(base, ffi::AVPACKET_FLAGS_OFFSET);
            let data_ptr: *const u8 = ffi::read_at(base, ffi::AVPACKET_DATA_OFFSET);
            let size: c_int = ffi::read_at(base, ffi::AVPACKET_SIZE_OFFSET);

            out.clear();
            if size > 0 && !data_ptr.is_null() {
                out.extend_from_slice(std::slice::from_raw_parts(data_ptr, size as usize));
            }
            (self.ff.api().av_packet_unref)(self.pkt);

            PacketMeta {
                pts: if pts == ffi::AV_NOPTS_VALUE { 0 } else { pts },
                dts: (dts != ffi::AV_NOPTS_VALUE).then_some(dts),
                duration: (duration > 0).then_some(duration),
                is_keyframe: (flags & ffi::AV_PKT_FLAG_KEY) != 0,
            }
        };
        Ok(Some(meta))
    }

    fn drain_to_pending(&mut self) -> Result<(), CodecError> {
        loop {
            let mut buf = Vec::new();
            match self.receive_raw_packet(&mut buf)? {
                Some(meta) => self.pending_packets.push_back((buf, meta)),
                None => return Ok(()),
            }
        }
    }
}

impl AudioEncoder for FfmpegAudioEncoder {
    fn backend(&self) -> CodecBackendId {
        CodecBackendId::FfmpegRoyaltyFree
    }

    fn push_audio(&mut self, buf: &AudioBuffer) -> Result<(), CodecError> {
        let backend = CodecBackendId::FfmpegRoyaltyFree;
        if buf.data.is_empty() {
            return Ok(());
        }
        let converted;
        let src = if buf.sample_rate != self.sample_rate
            || buf.channels != self.channels
            || buf.format != self.fifo_fmt
        {
            converted = self
                .ff
                .resample_audio_buffer(buf, self.sample_rate, self.channels, self.fifo_fmt)
                .map_err(|e| CodecError::BackendFailed {
                    backend,
                    detail: e.to_string(),
                })?;
            &converted
        } else {
            buf
        };

        let frame_bytes = usize::from(self.channels) * self.fifo_fmt.bytes_per_sample();
        if frame_bytes == 0 || !src.data.len().is_multiple_of(frame_bytes) {
            return Err(CodecError::BackendFailed {
                backend,
                detail: "audio buffer length is not aligned to sample frame size".into(),
            });
        }
        self.fifo.extend_from_slice(&src.data);

        if self.frame_size == 0 {
            let total_samples = self.fifo.len() / frame_bytes;
            if total_samples > 0 {
                self.send_fifo_chunk(total_samples)?;
            }
        } else {
            while self.fifo.len() / frame_bytes >= self.frame_size {
                self.send_fifo_chunk(self.frame_size)?;
            }
        }
        Ok(())
    }

    fn pull_packet(&mut self, out: &mut Vec<u8>) -> Result<Option<PacketMeta>, CodecError> {
        if let Some((buf, meta)) = self.pending_packets.pop_front() {
            out.clear();
            out.extend_from_slice(&buf);
            return Ok(Some(meta));
        }
        self.receive_raw_packet(out)
    }

    fn finish(&mut self) -> Result<(), CodecError> {
        let frame_bytes = usize::from(self.channels) * self.fifo_fmt.bytes_per_sample();
        let remaining = self.fifo.len().checked_div(frame_bytes).unwrap_or(0);
        if remaining > 0 {
            self.send_fifo_chunk(remaining)?;
        }
        // SAFETY: Passing null frame flushes delayed packets.
        let rc = unsafe { (self.ff.api().avcodec_send_frame)(self.ctx, null()) };
        if rc < 0 && rc != ffi::AVERROR_EOF {
            return Err(CodecError::BackendFailed {
                backend: CodecBackendId::FfmpegRoyaltyFree,
                detail: format!(
                    "avcodec_send_frame(audio flush) failed ({rc}): {}",
                    self.ff.strerror(rc)
                ),
            });
        }
        Ok(())
    }

    fn extradata(&self) -> &[u8] {
        &self.extradata
    }
}

impl Drop for FfmpegAudioEncoder {
    fn drop(&mut self) {
        // SAFETY: Releases owned FFmpeg objects.
        unsafe {
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.frame.is_null() {
                (self.ff.api().av_frame_free)(&mut self.frame);
            }
            if !self.ctx.is_null() {
                (self.ff.api().avcodec_free_context)(&mut self.ctx);
            }
        }
    }
}
