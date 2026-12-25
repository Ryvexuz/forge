//! Container demuxing, multi-stream A/V muxing, stream probing, and bitstream filtering
//! backed by staged LGPL `libavformat` + `libavcodec` (`av_bsf_*`).
//!
//! Shared across all Broadsword codec backends so NVDEC, VA-API, Media Foundation, OpenH264,
//! and FFmpeg backends consume elementary [`EncodedPacket`] streams without reimplementing
//! MP4/MOV/MKV/WebM/OGG/WAV container parsing.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_uint};
use std::fmt;
use std::path::Path;
use std::ptr::{null, null_mut};

use crate::audio::AudioSampleFormat;
use crate::codec::{
    AudioCodec, AudioStreamConfig, CodecError, CodecId, ColorMetadata, EncodedPacket, Rational,
    VideoCodec, VideoStreamConfig,
};
use crate::ffmpeg_native::{FfmpegError, FfmpegNative, ffi};
use crate::limits::DecodeLimits;
use crate::shared_input::SharedInput;

/// Errors returned by container demuxing, muxing, probing, and bitstream filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerError {
    InvalidInput(String),
    LimitsExceeded(String),
    UnsupportedCodec { codec_id: i32 },
    Ffmpeg(String),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "container invalid input: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "container DecodeLimits exceeded: {msg}"),
            Self::UnsupportedCodec { codec_id } => {
                write!(f, "unsupported container codec_id={codec_id}")
            }
            Self::Ffmpeg(msg) => write!(f, "container FFmpeg error: {msg}"),
        }
    }
}

impl std::error::Error for ContainerError {}

impl From<FfmpegError> for ContainerError {
    fn from(err: FfmpegError) -> Self {
        match err {
            FfmpegError::InvalidInput(s) => Self::InvalidInput(s),
            FfmpegError::LimitsExceeded(s) => Self::LimitsExceeded(s),
            other => Self::Ffmpeg(other.to_string()),
        }
    }
}

impl From<ContainerError> for CodecError {
    fn from(err: ContainerError) -> Self {
        match err {
            ContainerError::LimitsExceeded(s) => Self::LimitsExceeded(s),
            other => Self::Container(other.to_string()),
        }
    }
}

/// High-level track type inside a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
}

/// Metadata describing one demuxed video or audio track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub stream_index: usize,
    pub kind: TrackKind,
    pub codec: CodecId,
    pub time_base: Rational,
    pub duration: Option<i64>,
    pub nb_frames: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub framerate: Option<Rational>,
    pub color: Option<ColorMetadata>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub extradata: Vec<u8>,
}

/// Summary metadata for an opened media container (replaces subprocess `ffprobe`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    pub format_name: String,
    pub duration_us: Option<i64>,
    pub tracks: Vec<TrackInfo>,
}

impl ContainerInfo {
    #[must_use]
    pub fn first_video(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Video)
    }

    #[must_use]
    pub fn first_audio(&self) -> Option<&TrackInfo> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Audio)
    }
}

/// Owned compressed elementary packet produced by [`Demuxer`] or [`BitstreamFilter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedPacket {
    pub stream_index: usize,
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub is_keyframe: bool,
}

impl OwnedPacket {
    #[must_use]
    pub fn as_encoded(&self) -> EncodedPacket<'_> {
        EncodedPacket {
            data: &self.data,
            pts: self.pts,
            dts: self.dts,
            duration: self.duration,
            is_keyframe: self.is_keyframe,
        }
    }
}

/// Options controlling automatic bitstream filtering during demuxing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemuxerOptions {
    /// Automatically apply `h264_mp4toannexb` / `hevc_mp4toannexb` when MP4/MOV length-prefixed
    /// H.264/HEVC tracks are demuxed (producing Annex B elementary packets for HW/elementary decoders).
    pub annexb_h264_hevc: bool,
    /// Automatically apply `aac_adtstoasc` when raw ADTS AAC streams have no extradata.
    pub aac_adts_to_asc: bool,
}

impl DemuxerOptions {
    /// Emits Annex B elementary streams for MP4/MOV H.264 and HEVC tracks.
    #[must_use]
    pub const fn annexb() -> Self {
        Self {
            annexb_h264_hevc: true,
            aac_adts_to_asc: false,
        }
    }
}

pub(crate) fn av_codec_id_to_codec(codec_id: c_int) -> Option<CodecId> {
    match codec_id {
        ffi::AV_CODEC_ID_AV1 => Some(CodecId::Video(VideoCodec::Av1)),
        ffi::AV_CODEC_ID_VP9 => Some(CodecId::Video(VideoCodec::Vp9)),
        ffi::AV_CODEC_ID_VP8 => Some(CodecId::Video(VideoCodec::Vp8)),
        ffi::AV_CODEC_ID_FFV1 => Some(CodecId::Video(VideoCodec::Ffv1)),
        ffi::AV_CODEC_ID_MJPEG => Some(CodecId::Video(VideoCodec::Mjpeg)),
        ffi::AV_CODEC_ID_H264 => Some(CodecId::Video(VideoCodec::H264)),
        ffi::AV_CODEC_ID_HEVC => Some(CodecId::Video(VideoCodec::Hevc)),
        ffi::AV_CODEC_ID_OPUS => Some(CodecId::Audio(AudioCodec::Opus)),
        ffi::AV_CODEC_ID_FLAC => Some(CodecId::Audio(AudioCodec::Flac)),
        ffi::AV_CODEC_ID_VORBIS => Some(CodecId::Audio(AudioCodec::Vorbis)),
        ffi::AV_CODEC_ID_PCM_S16LE => Some(CodecId::Audio(AudioCodec::PcmS16Le)),
        ffi::AV_CODEC_ID_PCM_F32LE => Some(CodecId::Audio(AudioCodec::PcmF32Le)),
        ffi::AV_CODEC_ID_AAC => Some(CodecId::Audio(AudioCodec::Aac)),
        _ => None,
    }
}

pub(crate) fn codec_to_av_codec_id(codec: CodecId) -> c_int {
    match codec {
        CodecId::Video(VideoCodec::Av1) => ffi::AV_CODEC_ID_AV1,
        CodecId::Video(VideoCodec::Vp9) => ffi::AV_CODEC_ID_VP9,
        CodecId::Video(VideoCodec::Vp8) => ffi::AV_CODEC_ID_VP8,
        CodecId::Video(VideoCodec::Ffv1) => ffi::AV_CODEC_ID_FFV1,
        CodecId::Video(VideoCodec::Mjpeg) => ffi::AV_CODEC_ID_MJPEG,
        CodecId::Video(VideoCodec::H264) => ffi::AV_CODEC_ID_H264,
        CodecId::Video(VideoCodec::Hevc) => ffi::AV_CODEC_ID_HEVC,
        CodecId::Audio(AudioCodec::Opus) => ffi::AV_CODEC_ID_OPUS,
        CodecId::Audio(AudioCodec::Flac) => ffi::AV_CODEC_ID_FLAC,
        CodecId::Audio(AudioCodec::Vorbis) => ffi::AV_CODEC_ID_VORBIS,
        CodecId::Audio(AudioCodec::PcmS16Le) => ffi::AV_CODEC_ID_PCM_S16LE,
        CodecId::Audio(AudioCodec::PcmF32Le) => ffi::AV_CODEC_ID_PCM_F32LE,
        CodecId::Audio(AudioCodec::Aac) => ffi::AV_CODEC_ID_AAC,
    }
}

fn path_to_cstring(path: &Path) -> Result<CString, ContainerError> {
    let s = path
        .to_str()
        .ok_or_else(|| ContainerError::InvalidInput("path is not valid UTF-8".into()))?;
    CString::new(s).map_err(|_| ContainerError::InvalidInput("path contains NUL byte".into()))
}

fn read_color_metadata(cp_base: *const u8) -> Option<ColorMetadata> {
    // SAFETY: Caller ensures `cp_base` points to a valid `AVCodecParameters`.
    let (range, pri, trc, spc) = unsafe {
        (
            ffi::read_at::<c_int>(cp_base, ffi::AVCODECPAR_COLOR_RANGE_OFFSET),
            ffi::read_at::<c_int>(cp_base, ffi::AVCODECPAR_COLOR_PRIMARIES_OFFSET),
            ffi::read_at::<c_int>(cp_base, ffi::AVCODECPAR_COLOR_TRC_OFFSET),
            ffi::read_at::<c_int>(cp_base, ffi::AVCODECPAR_COLOR_SPACE_OFFSET),
        )
    };
    let full_range = match range {
        ffi::AVCOL_RANGE_JPEG => Some(true),
        ffi::AVCOL_RANGE_MPEG => Some(false),
        _ => None,
    };
    let primaries = u8::try_from(pri).ok().filter(|&v| v != 0 && v != 2);
    let transfer = u8::try_from(trc).ok().filter(|&v| v != 0 && v != 2);
    let matrix = u8::try_from(spc).ok().filter(|&v| v != 2);
    if full_range.is_none() && primaries.is_none() && transfer.is_none() && matrix.is_none() {
        None
    } else {
        Some(ColorMetadata {
            primaries,
            transfer,
            matrix,
            full_range,
        })
    }
}

unsafe fn copy_extradata_into_codecpar(
    ff: &FfmpegNative,
    par: *mut ffi::AVCodecParameters,
    extradata: &[u8],
) -> Result<(), ContainerError> {
    if extradata.is_empty() {
        return Ok(());
    }
    let size_i32 = c_int::try_from(extradata.len())
        .map_err(|_| ContainerError::InvalidInput("extradata length exceeds i32::MAX".into()))?;
    let alloc_len = extradata
        .len()
        .checked_add(ffi::AV_INPUT_BUFFER_PADDING_SIZE)
        .ok_or_else(|| ContainerError::InvalidInput("extradata length overflow".into()))?;
    // SAFETY: Allocates zero-initialized padded FFmpeg buffer owned by `par`.
    let buf = unsafe { (ff.api().av_mallocz)(alloc_len) }.cast::<u8>();
    if buf.is_null() {
        return Err(ContainerError::Ffmpeg(
            "av_mallocz returned null for extradata".into(),
        ));
    }
    // SAFETY: `buf` has at least `extradata.len() + AV_INPUT_BUFFER_PADDING_SIZE` writable bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(extradata.as_ptr(), buf, extradata.len());
        let pbase = par.cast::<u8>();
        let old: *mut u8 = ffi::read_at(pbase, ffi::AVCODECPAR_EXTRADATA_OFFSET);
        if !old.is_null() {
            (ff.api().av_free)(old.cast());
        }
        ffi::write_at::<*mut u8>(pbase, ffi::AVCODECPAR_EXTRADATA_OFFSET, buf);
        ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_EXTRADATA_SIZE_OFFSET, size_i32);
    }
    Ok(())
}

unsafe fn read_owned_packet(
    pkt: *const ffi::AVPacket,
    stream_index: usize,
    max_bytes: usize,
) -> Result<OwnedPacket, ContainerError> {
    // SAFETY: Caller guarantees `pkt` is a valid populated `AVPacket`.
    let (pts, dts, data_ptr, size, flags, duration) = unsafe {
        let base = pkt.cast::<u8>();
        (
            ffi::read_at::<i64>(base, ffi::AVPACKET_PTS_OFFSET),
            ffi::read_at::<i64>(base, ffi::AVPACKET_DTS_OFFSET),
            ffi::read_at::<*const u8>(base, ffi::AVPACKET_DATA_OFFSET),
            ffi::read_at::<c_int>(base, ffi::AVPACKET_SIZE_OFFSET),
            ffi::read_at::<c_int>(base, ffi::AVPACKET_FLAGS_OFFSET),
            ffi::read_at::<i64>(base, ffi::AVPACKET_DURATION_OFFSET),
        )
    };
    if size < 0 {
        return Err(ContainerError::InvalidInput(format!(
            "negative AVPacket size {size}"
        )));
    }
    let size_usize = size as usize;
    if size_usize > max_bytes {
        return Err(ContainerError::LimitsExceeded(format!(
            "packet size {size_usize} bytes exceeds DecodeLimits max_bytes {max_bytes}"
        )));
    }
    let data = if size_usize == 0 || data_ptr.is_null() {
        Vec::new()
    } else {
        // SAFETY: `data_ptr` is non-null with `size_usize` readable bytes inside `AVPacket`.
        unsafe { std::slice::from_raw_parts(data_ptr, size_usize) }.to_vec()
    };
    let resolved_pts = if pts != ffi::AV_NOPTS_VALUE {
        pts
    } else if dts != ffi::AV_NOPTS_VALUE {
        dts
    } else {
        0
    };
    let resolved_dts = (dts != ffi::AV_NOPTS_VALUE).then_some(dts);
    let resolved_dur = (duration > 0).then_some(duration);
    Ok(OwnedPacket {
        stream_index,
        data,
        pts: resolved_pts,
        dts: resolved_dts,
        duration: resolved_dur,
        is_keyframe: (flags & ffi::AV_PKT_FLAG_KEY) != 0,
    })
}

/// Safe wrapper over FFmpeg's `AVBSFContext` for framing conversions such as
/// `h264_mp4toannexb`, `hevc_mp4toannexb`, and `aac_adtstoasc`.
pub struct BitstreamFilter {
    ff: &'static FfmpegNative,
    ctx: *mut ffi::AVBSFContext,
    in_pkt: *mut ffi::AVPacket,
    out_pkt: *mut ffi::AVPacket,
}

// SAFETY: `BitstreamFilter` uniquely owns `ctx`, `in_pkt`, and `out_pkt`; `ff` is `&'static`.
unsafe impl Send for BitstreamFilter {}

impl BitstreamFilter {
    /// Creates and initializes a bitstream filter by FFmpeg name (e.g. `"h264_mp4toannexb"`,
    /// `"hevc_mp4toannexb"`, `"aac_adtstoasc"`).
    pub fn new(
        name: &str,
        codec: CodecId,
        extradata: &[u8],
        time_base: Rational,
    ) -> Result<Self, ContainerError> {
        let ff = FfmpegNative::global()?;
        let c_name = CString::new(name)
            .map_err(|_| ContainerError::InvalidInput("BSF name contains NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; `av_bsf_get_by_name` returns static pointer or null.
        let bsf = unsafe { (ff.api().av_bsf_get_by_name)(c_name.as_ptr()) };
        if bsf.is_null() {
            return Err(ContainerError::InvalidInput(format!(
                "bitstream filter `{name}` not found in staged libavcodec"
            )));
        }
        let mut ctx: *mut ffi::AVBSFContext = null_mut();
        // SAFETY: Allocates `AVBSFContext` for `bsf`.
        let alloc_rc = unsafe { (ff.api().av_bsf_alloc)(bsf, &mut ctx) };
        ff.check_rc("av_bsf_alloc", alloc_rc)?;
        if ctx.is_null() {
            return Err(ContainerError::Ffmpeg("av_bsf_alloc returned null".into()));
        }

        // SAFETY: Allocates input and output `AVPacket` handles for BSF filtering.
        let (in_pkt, out_pkt) =
            unsafe { ((ff.api().av_packet_alloc)(), (ff.api().av_packet_alloc)()) };
        if in_pkt.is_null() || out_pkt.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !in_pkt.is_null() {
                    let mut p = in_pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !out_pkt.is_null() {
                    let mut p = out_pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                (ff.api().av_bsf_free)(&mut ctx);
            }
            return Err(ContainerError::Ffmpeg(
                "av_packet_alloc returned null".into(),
            ));
        }

        let guard = Self {
            ff,
            ctx,
            in_pkt,
            out_pkt,
        };

        // SAFETY: `guard.ctx->par_in` was allocated by `av_bsf_alloc`.
        unsafe {
            let par_in: *mut ffi::AVCodecParameters =
                ffi::read_at(guard.ctx.cast::<u8>(), ffi::AVBSFCTX_PAR_IN_OFFSET);
            if par_in.is_null() {
                return Err(ContainerError::Ffmpeg("AVBSFContext.par_in is null".into()));
            }
            let pbase = par_in.cast::<u8>();
            let media_type = match codec {
                CodecId::Video(_) => ffi::AVMEDIA_TYPE_VIDEO,
                CodecId::Audio(_) => ffi::AVMEDIA_TYPE_AUDIO,
            };
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_CODEC_TYPE_OFFSET, media_type);
            ffi::write_at::<c_int>(
                pbase,
                ffi::AVCODECPAR_CODEC_ID_OFFSET,
                codec_to_av_codec_id(codec),
            );
            copy_extradata_into_codecpar(ff, par_in, extradata)?;
            ffi::write_at::<ffi::AVRational>(
                guard.ctx.cast::<u8>(),
                ffi::AVBSFCTX_TIME_BASE_IN_OFFSET,
                ffi::AVRational {
                    num: time_base.num,
                    den: time_base.den,
                },
            );
        }

        // SAFETY: `par_in` is populated for the filter.
        let init_rc = unsafe { (ff.api().av_bsf_init)(guard.ctx) };
        ff.check_rc("av_bsf_init", init_rc)?;
        Ok(guard)
    }

    unsafe fn from_codecpar(
        ff: &'static FfmpegNative,
        name: &str,
        codecpar: *const ffi::AVCodecParameters,
        time_base: ffi::AVRational,
    ) -> Result<Self, ContainerError> {
        let c_name = CString::new(name)
            .map_err(|_| ContainerError::InvalidInput("BSF name contains NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; returns static `AVBitStreamFilter` pointer or null.
        let bsf = unsafe { (ff.api().av_bsf_get_by_name)(c_name.as_ptr()) };
        if bsf.is_null() {
            return Err(ContainerError::InvalidInput(format!(
                "bitstream filter `{name}` not found in staged libavcodec"
            )));
        }
        let mut ctx: *mut ffi::AVBSFContext = null_mut();
        // SAFETY: Allocates `AVBSFContext` and input/output packets for `bsf`.
        let (alloc_rc, in_pkt, out_pkt) = unsafe {
            let rc = (ff.api().av_bsf_alloc)(bsf, &mut ctx);
            let p_in = (ff.api().av_packet_alloc)();
            let p_out = (ff.api().av_packet_alloc)();
            (rc, p_in, p_out)
        };
        ff.check_rc("av_bsf_alloc", alloc_rc)?;
        if ctx.is_null() || in_pkt.is_null() || out_pkt.is_null() {
            // SAFETY: Releases whichever non-null objects were allocated above before returning error.
            unsafe {
                if !in_pkt.is_null() {
                    let mut p = in_pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !out_pkt.is_null() {
                    let mut p = out_pkt;
                    (ff.api().av_packet_free)(&mut p);
                }
                if !ctx.is_null() {
                    (ff.api().av_bsf_free)(&mut ctx);
                }
            }
            return Err(ContainerError::Ffmpeg(
                "BSF allocation returned null".into(),
            ));
        }
        let guard = Self {
            ff,
            ctx,
            in_pkt,
            out_pkt,
        };
        // SAFETY: Copies stream `codecpar` into `guard.ctx->par_in`, sets timebase, and initializes BSF.
        unsafe {
            let par_in: *mut ffi::AVCodecParameters =
                ffi::read_at(guard.ctx.cast::<u8>(), ffi::AVBSFCTX_PAR_IN_OFFSET);
            let copy_rc = (ff.api().avcodec_parameters_copy)(par_in, codecpar);
            ff.check_rc("avcodec_parameters_copy", copy_rc)?;
            ffi::write_at::<ffi::AVRational>(
                guard.ctx.cast::<u8>(),
                ffi::AVBSFCTX_TIME_BASE_IN_OFFSET,
                time_base,
            );
            let init_rc = (ff.api().av_bsf_init)(guard.ctx);
            ff.check_rc("av_bsf_init", init_rc)?;
        }
        Ok(guard)
    }

    /// Output extradata produced by the initialized bitstream filter (e.g. ASC from `aac_adtstoasc`).
    #[must_use]
    pub fn out_extradata(&self) -> Vec<u8> {
        // SAFETY: `self.ctx->par_out` is valid after `av_bsf_init`.
        unsafe {
            let par_out: *const ffi::AVCodecParameters =
                ffi::read_at(self.ctx.cast::<u8>(), ffi::AVBSFCTX_PAR_OUT_OFFSET);
            if par_out.is_null() {
                return Vec::new();
            }
            let ptr: *const u8 =
                ffi::read_at(par_out.cast::<u8>(), ffi::AVCODECPAR_EXTRADATA_OFFSET);
            let sz: c_int =
                ffi::read_at(par_out.cast::<u8>(), ffi::AVCODECPAR_EXTRADATA_SIZE_OFFSET);
            if ptr.is_null() || sz <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, sz as usize).to_vec()
            }
        }
    }

    /// Filters one borrowed packet and returns all resulting filtered packets.
    pub fn filter_packet(
        &mut self,
        stream_index: usize,
        pkt: &EncodedPacket<'_>,
        max_bytes: usize,
    ) -> Result<Vec<OwnedPacket>, ContainerError> {
        let len_i32 = c_int::try_from(pkt.data.len())
            .map_err(|_| ContainerError::InvalidInput("packet length exceeds i32::MAX".into()))?;
        // SAFETY: Populates `self.in_pkt` with packet bytes and metadata.
        unsafe {
            (self.ff.api().av_packet_unref)(self.in_pkt);
            let new_rc = (self.ff.api().av_new_packet)(self.in_pkt, len_i32);
            self.ff.check_rc("av_new_packet", new_rc)?;
            let dst: *mut u8 = ffi::read_at(self.in_pkt.cast::<u8>(), ffi::AVPACKET_DATA_OFFSET);
            if !pkt.data.is_empty() && !dst.is_null() {
                std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), dst, pkt.data.len());
            }
            let base = self.in_pkt.cast::<u8>();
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
            let send_rc = (self.ff.api().av_bsf_send_packet)(self.ctx, self.in_pkt);
            (self.ff.api().av_packet_unref)(self.in_pkt);
            self.ff.check_rc("av_bsf_send_packet", send_rc)?;
        }
        self.drain_packets(stream_index, max_bytes)
    }

    /// Flushes any delayed packets from the bitstream filter.
    pub fn flush(
        &mut self,
        stream_index: usize,
        max_bytes: usize,
    ) -> Result<Vec<OwnedPacket>, ContainerError> {
        // SAFETY: Passing null packet flushes the BSF.
        let rc = unsafe { (self.ff.api().av_bsf_send_packet)(self.ctx, null_mut()) };
        if rc < 0 && rc != ffi::AVERROR_EOF {
            self.ff.check_rc("av_bsf_send_packet(flush)", rc)?;
        }
        self.drain_packets(stream_index, max_bytes)
    }

    /// Discards all buffered state inside the filter (`av_bsf_flush`) so it can accept packets
    /// from a new position in the stream, e.g. after [`Demuxer::seek_to_pts`]. Pending output
    /// packets are dropped; the filter's configuration and extradata are preserved.
    pub fn reset(&mut self) {
        // SAFETY: `self.ctx` is a valid initialized `AVBSFContext` owned by `self`.
        unsafe { (self.ff.api().av_bsf_flush)(self.ctx) };
    }

    unsafe fn push_raw_avpacket(
        &mut self,
        raw_pkt: *mut ffi::AVPacket,
        stream_index: usize,
        max_bytes: usize,
    ) -> Result<Vec<OwnedPacket>, ContainerError> {
        // SAFETY: `av_bsf_send_packet` consumes `raw_pkt`'s buffer reference on success.
        let rc = unsafe { (self.ff.api().av_bsf_send_packet)(self.ctx, raw_pkt) };
        self.ff.check_rc("av_bsf_send_packet", rc)?;
        self.drain_packets(stream_index, max_bytes)
    }

    fn drain_packets(
        &mut self,
        stream_index: usize,
        max_bytes: usize,
    ) -> Result<Vec<OwnedPacket>, ContainerError> {
        let mut out = Vec::new();
        loop {
            // SAFETY: Receives next filtered packet into `self.out_pkt`.
            let rc = unsafe { (self.ff.api().av_bsf_receive_packet)(self.ctx, self.out_pkt) };
            if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
                break;
            }
            self.ff.check_rc("av_bsf_receive_packet", rc)?;
            // SAFETY: `self.out_pkt` is valid until `av_packet_unref`.
            let pkt_res = unsafe { read_owned_packet(self.out_pkt, stream_index, max_bytes) };
            // SAFETY: Releases packet buffer reference after copying out bytes.
            unsafe { (self.ff.api().av_packet_unref)(self.out_pkt) };
            out.push(pkt_res?);
        }
        Ok(out)
    }
}

impl Drop for BitstreamFilter {
    fn drop(&mut self) {
        // SAFETY: All pointers were allocated by FFmpeg and are owned exclusively by `self`.
        unsafe {
            if !self.in_pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.in_pkt);
            }
            if !self.out_pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.out_pkt);
            }
            if !self.ctx.is_null() {
                (self.ff.api().av_bsf_free)(&mut self.ctx);
            }
        }
    }
}

/// Probes container metadata and track list in-process without spawning `ffprobe`.
pub fn probe_file(path: &Path, limits: &DecodeLimits) -> Result<ContainerInfo, ContainerError> {
    let demuxer = Demuxer::open(path, limits)?;
    Ok(demuxer.info().clone())
}

/// In-process container demuxer producing elementary [`OwnedPacket`]s and [`TrackInfo`].
pub struct Demuxer {
    ff: &'static FfmpegNative,
    fmt_ctx: *mut ffi::AVFormatContext,
    pkt: *mut ffi::AVPacket,
    limits: DecodeLimits,
    info: ContainerInfo,
    bsfs: Vec<Option<BitstreamFilter>>,
    pending: VecDeque<OwnedPacket>,
    eof: bool,
    /// Set where FFmpeg reads through our own handle. Dropped after `fmt_ctx`
    /// is closed.
    _input: Option<SharedInput>,
}

// SAFETY: `Demuxer` uniquely owns `fmt_ctx`, `pkt`, `bsfs`, and `_input`; `ff` is `&'static`.
unsafe impl Send for Demuxer {}

impl Demuxer {
    /// Opens a media container file using default demuxing options (raw container packets).
    pub fn open(path: &Path, limits: &DecodeLimits) -> Result<Self, ContainerError> {
        Self::open_with_options(path, limits, DemuxerOptions::default())
    }

    /// Opens a media container file with explicit bitstream-filter options.
    pub fn open_with_options(
        path: &Path,
        limits: &DecodeLimits,
        options: DemuxerOptions,
    ) -> Result<Self, ContainerError> {
        // A decoder can stay open, and on Windows FFmpeg's own file access
        // would then keep the user from renaming or deleting the file.
        Self::open_reading(path, limits, options, cfg!(windows))
    }

    pub(crate) fn open_reading(
        path: &Path,
        limits: &DecodeLimits,
        options: DemuxerOptions,
        own_handle: bool,
    ) -> Result<Self, ContainerError> {
        if !path.is_file() {
            return Err(ContainerError::InvalidInput(format!(
                "input media file does not exist: {}",
                path.display()
            )));
        }
        let meta = std::fs::metadata(path)
            .map_err(|e| ContainerError::InvalidInput(format!("metadata failed: {e}")))?;
        if usize::try_from(meta.len()).unwrap_or(usize::MAX) > limits.max_bytes {
            return Err(ContainerError::LimitsExceeded(format!(
                "input file size {} bytes exceeds DecodeLimits max_bytes {}",
                meta.len(),
                limits.max_bytes
            )));
        }

        let ff = FfmpegNative::global()?;
        let c_path = path_to_cstring(path)?;

        let mut input = None;
        let mut fmt_ctx: *mut ffi::AVFormatContext = null_mut();
        if own_handle {
            let (shared, context) =
                SharedInput::open(ff, path, &c_path).map_err(ContainerError::Ffmpeg)?;
            input = Some(shared);
            fmt_ctx = context;
        } else {
            // SAFETY: Opens input container via `avformat_open_input`.
            let open_rc = unsafe {
                (ff.api().avformat_open_input)(&mut fmt_ctx, c_path.as_ptr(), null(), null_mut())
            };
            if open_rc < 0 || fmt_ctx.is_null() {
                return Err(ContainerError::Ffmpeg(format!(
                    "avformat_open_input failed ({open_rc}): {}",
                    ff.strerror(open_rc)
                )));
            }
        }

        // SAFETY: Allocates reusable `AVPacket` for demuxing.
        let pkt = unsafe { (ff.api().av_packet_alloc)() };
        if pkt.is_null() {
            // SAFETY: Closes opened `AVFormatContext` on packet allocation failure.
            unsafe { (ff.api().avformat_close_input)(&mut fmt_ctx) };
            return Err(ContainerError::Ffmpeg(
                "av_packet_alloc returned null".into(),
            ));
        }

        let mut demux = Self {
            ff,
            fmt_ctx,
            pkt,
            limits: *limits,
            info: ContainerInfo {
                format_name: String::new(),
                duration_us: None,
                tracks: Vec::new(),
            },
            bsfs: Vec::new(),
            pending: VecDeque::new(),
            eof: false,
            _input: input,
        };

        // SAFETY: Populates stream info on opened input `AVFormatContext`.
        let info_rc = unsafe { (ff.api().avformat_find_stream_info)(demux.fmt_ctx, null_mut()) };
        ff.check_rc("avformat_find_stream_info", info_rc)?;

        // SAFETY: Inspects container format name, duration, and every `AVStream`.
        unsafe {
            let fbase = demux.fmt_ctx.cast::<u8>();
            let iformat: *const ffi::AVInputFormat =
                ffi::read_at(fbase, ffi::AVFORMATCTX_IFORMAT_OFFSET);
            let format_name = if !iformat.is_null() {
                let name_ptr: *const c_char =
                    ffi::read_at(iformat.cast::<u8>(), ffi::AVINPUTFORMAT_NAME_OFFSET);
                if name_ptr.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(name_ptr).to_string_lossy().into_owned()
                }
            } else {
                String::new()
            };
            let raw_dur: i64 = ffi::read_at(fbase, ffi::AVFORMATCTX_DURATION_OFFSET);
            let duration_us = (raw_dur != ffi::AV_NOPTS_VALUE && raw_dur >= 0).then_some(raw_dur);

            let nb_streams: c_uint = ffi::read_at(fbase, ffi::AVFORMATCTX_NB_STREAMS_OFFSET);
            let streams_ptr: *const *mut ffi::AVStream =
                ffi::read_at(fbase, ffi::AVFORMATCTX_STREAMS_OFFSET);

            let mut tracks = Vec::new();
            let mut bsfs: Vec<Option<BitstreamFilter>> = Vec::with_capacity(nb_streams as usize);

            for idx in 0..(nb_streams as usize) {
                let stream = *streams_ptr.add(idx);
                if stream.is_null() {
                    bsfs.push(None);
                    continue;
                }
                let sbase = stream.cast::<u8>();
                let cp: *const ffi::AVCodecParameters =
                    ffi::read_at(sbase, ffi::AVSTREAM_CODECPAR_OFFSET);
                if cp.is_null() {
                    bsfs.push(None);
                    continue;
                }
                let cp_base = cp.cast::<u8>();
                let codec_type: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_CODEC_TYPE_OFFSET);
                let codec_id: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_CODEC_ID_OFFSET);
                let Some(codec) = av_codec_id_to_codec(codec_id) else {
                    bsfs.push(None);
                    continue;
                };
                let kind = match codec_type {
                    ffi::AVMEDIA_TYPE_VIDEO => TrackKind::Video,
                    ffi::AVMEDIA_TYPE_AUDIO => TrackKind::Audio,
                    _ => {
                        bsfs.push(None);
                        continue;
                    }
                };

                let tb: ffi::AVRational = ffi::read_at(sbase, ffi::AVSTREAM_TIME_BASE_OFFSET);
                let raw_sdur: i64 = ffi::read_at(sbase, ffi::AVSTREAM_DURATION_OFFSET);
                let raw_nb_frames: i64 = ffi::read_at(sbase, ffi::AVSTREAM_NB_FRAMES_OFFSET);
                let avg_fr: ffi::AVRational =
                    ffi::read_at(sbase, ffi::AVSTREAM_AVG_FRAME_RATE_OFFSET);

                let ext_ptr: *const u8 = ffi::read_at(cp_base, ffi::AVCODECPAR_EXTRADATA_OFFSET);
                let ext_sz: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_EXTRADATA_SIZE_OFFSET);
                let mut extradata = if !ext_ptr.is_null() && ext_sz > 0 {
                    std::slice::from_raw_parts(ext_ptr, ext_sz as usize).to_vec()
                } else {
                    Vec::new()
                };

                let mut attached_bsf: Option<BitstreamFilter> = None;
                if options.annexb_h264_hevc
                    && codec == CodecId::Video(VideoCodec::H264)
                    && extradata.first() == Some(&1)
                {
                    let bsf = BitstreamFilter::from_codecpar(ff, "h264_mp4toannexb", cp, tb)?;
                    extradata = bsf.out_extradata();
                    attached_bsf = Some(bsf);
                } else if options.annexb_h264_hevc
                    && codec == CodecId::Video(VideoCodec::Hevc)
                    && extradata.first() == Some(&1)
                {
                    let bsf = BitstreamFilter::from_codecpar(ff, "hevc_mp4toannexb", cp, tb)?;
                    extradata = bsf.out_extradata();
                    attached_bsf = Some(bsf);
                } else if options.aac_adts_to_asc
                    && codec == CodecId::Audio(AudioCodec::Aac)
                    && extradata.is_empty()
                {
                    let bsf = BitstreamFilter::from_codecpar(ff, "aac_adtstoasc", cp, tb)?;
                    extradata = bsf.out_extradata();
                    attached_bsf = Some(bsf);
                }

                let (width, height, framerate, color, sample_rate, channels) = match kind {
                    TrackKind::Video => {
                        let w: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_WIDTH_OFFSET);
                        let h: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_HEIGHT_OFFSET);
                        let fr = (avg_fr.num > 0 && avg_fr.den > 0)
                            .then_some(Rational::new(avg_fr.num, avg_fr.den));
                        (
                            u32::try_from(w).ok().filter(|&v| v > 0),
                            u32::try_from(h).ok().filter(|&v| v > 0),
                            fr,
                            read_color_metadata(cp_base),
                            None,
                            None,
                        )
                    }
                    TrackKind::Audio => {
                        let sr: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_SAMPLE_RATE_OFFSET);
                        let nb_ch: c_int = ffi::read_at(
                            cp_base,
                            ffi::AVCODECPAR_CH_LAYOUT_OFFSET + ffi::AVCHLAYOUT_NB_CHANNELS_OFFSET,
                        );
                        (
                            None,
                            None,
                            None,
                            None,
                            u32::try_from(sr).ok().filter(|&v| v > 0),
                            u16::try_from(nb_ch).ok().filter(|&v| v > 0),
                        )
                    }
                };

                tracks.push(TrackInfo {
                    stream_index: idx,
                    kind,
                    codec,
                    time_base: Rational::new(tb.num, tb.den),
                    duration: (raw_sdur != ffi::AV_NOPTS_VALUE && raw_sdur >= 0)
                        .then_some(raw_sdur),
                    nb_frames: u64::try_from(raw_nb_frames).ok().filter(|&v| v > 0),
                    width,
                    height,
                    framerate,
                    color,
                    sample_rate,
                    channels,
                    extradata,
                });
                bsfs.push(attached_bsf);
            }

            demux.info = ContainerInfo {
                format_name,
                duration_us,
                tracks,
            };
            demux.bsfs = bsfs;
        }

        Ok(demux)
    }

    #[must_use]
    pub fn info(&self) -> &ContainerInfo {
        &self.info
    }

    #[must_use]
    pub fn tracks(&self) -> &[TrackInfo] {
        &self.info.tracks
    }

    /// Constructs a [`VideoStreamConfig`] for `stream_index` after enforcing `limits`.
    pub fn video_stream_config(
        &self,
        stream_index: usize,
        limits: DecodeLimits,
    ) -> Result<VideoStreamConfig, ContainerError> {
        let track = self
            .info
            .tracks
            .iter()
            .find(|t| t.stream_index == stream_index && t.kind == TrackKind::Video)
            .ok_or_else(|| {
                ContainerError::InvalidInput(format!(
                    "no video track at stream_index={stream_index}"
                ))
            })?;
        let CodecId::Video(codec) = track.codec else {
            return Err(ContainerError::InvalidInput(
                "track codec is not video".into(),
            ));
        };
        let width = track.width.unwrap_or(0);
        let height = track.height.unwrap_or(0);
        if width > 0 && height > 0 {
            limits
                .check_dimensions(width, height, 4)
                .map_err(ContainerError::LimitsExceeded)?;
        }
        Ok(VideoStreamConfig {
            codec,
            width,
            height,
            time_base: track.time_base,
            framerate: track.framerate,
            bitrate_kbps: None,
            gop_size: None,
            extradata: track.extradata.clone(),
            color: track.color,
            limits,
        })
    }

    /// Constructs an [`AudioStreamConfig`] for `stream_index` after enforcing `limits`.
    pub fn audio_stream_config(
        &self,
        stream_index: usize,
        limits: DecodeLimits,
    ) -> Result<AudioStreamConfig, ContainerError> {
        let track = self
            .info
            .tracks
            .iter()
            .find(|t| t.stream_index == stream_index && t.kind == TrackKind::Audio)
            .ok_or_else(|| {
                ContainerError::InvalidInput(format!(
                    "no audio track at stream_index={stream_index}"
                ))
            })?;
        let CodecId::Audio(codec) = track.codec else {
            return Err(ContainerError::InvalidInput(
                "track codec is not audio".into(),
            ));
        };
        let sample_rate = track.sample_rate.unwrap_or(0);
        let channels = track.channels.unwrap_or(0);
        if sample_rate > 0 && channels > 0 {
            limits
                .check_audio(channels, sample_rate, 1, usize::from(channels) * 4)
                .map_err(ContainerError::LimitsExceeded)?;
        }
        let sample_format = match codec {
            AudioCodec::PcmF32Le => AudioSampleFormat::F32,
            _ => AudioSampleFormat::I16,
        };
        Ok(AudioStreamConfig {
            codec,
            sample_rate,
            channels,
            sample_format,
            bitrate_kbps: None,
            extradata: track.extradata.clone(),
            limits,
        })
    }

    /// Seeks the container so that the next packets returned by [`Demuxer::next_packet`] start at
    /// the nearest keyframe at or before `pts` on `stream_index` (`AVSEEK_FLAG_BACKWARD`).
    ///
    /// `pts` is expressed in that track's [`TrackInfo::time_base`]. Any buffered packets and
    /// attached bitstream-filter state are discarded and the EOF flag is cleared, so sequential
    /// reading resumes from the new position. Exact (non-keyframe) positioning is the caller's
    /// job: decode forward from the keyframe and drop frames before the target, as
    /// [`crate::pipeline::VideoStreamReader::seek_to_pts`] does.
    pub fn seek_to_pts(&mut self, stream_index: usize, pts: i64) -> Result<(), ContainerError> {
        if stream_index >= self.bsfs.len() {
            return Err(ContainerError::InvalidInput(format!(
                "seek stream_index={stream_index} out of range (container has {} streams)",
                self.bsfs.len()
            )));
        }
        let sidx = c_int::try_from(stream_index)
            .map_err(|_| ContainerError::InvalidInput("stream_index exceeds i32::MAX".into()))?;
        self.seek_raw(sidx, pts)
    }

    /// Seeks every stream to the nearest keyframe at or before `us` microseconds from the start
    /// of the container (FFmpeg's default stream, `AV_TIME_BASE` units).
    pub fn seek_to_timestamp_us(&mut self, us: i64) -> Result<(), ContainerError> {
        if us < 0 {
            return Err(ContainerError::InvalidInput(format!(
                "seek timestamp {us} us must be >= 0"
            )));
        }
        self.seek_raw(-1, us)
    }

    fn seek_raw(&mut self, stream_index: c_int, ts: i64) -> Result<(), ContainerError> {
        // SAFETY: `self.fmt_ctx` is a valid opened input `AVFormatContext`.
        let rc = unsafe {
            (self.ff.api().av_seek_frame)(self.fmt_ctx, stream_index, ts, ffi::AVSEEK_FLAG_BACKWARD)
        };
        self.ff.check_rc("av_seek_frame", rc)?;
        self.pending.clear();
        self.eof = false;
        for bsf in self.bsfs.iter_mut().flatten() {
            bsf.reset();
        }
        Ok(())
    }

    /// Reads the next elementary packet from the container (applying any attached BSF).
    /// Returns `Ok(None)` cleanly on EOF.
    pub fn next_packet(&mut self) -> Result<Option<OwnedPacket>, ContainerError> {
        loop {
            if let Some(pkt) = self.pending.pop_front() {
                return Ok(Some(pkt));
            }
            if self.eof {
                return Ok(None);
            }
            // SAFETY: Reads next packet from opened `AVFormatContext`.
            let rc = unsafe { (self.ff.api().av_read_frame)(self.fmt_ctx, self.pkt) };
            if rc == ffi::AVERROR_EOF {
                self.eof = true;
                for (sidx, bsf_opt) in self.bsfs.iter_mut().enumerate() {
                    if let Some(bsf) = bsf_opt {
                        let flushed = bsf.flush(sidx, self.limits.max_bytes)?;
                        self.pending.extend(flushed);
                    }
                }
                continue;
            }
            self.ff.check_rc("av_read_frame", rc)?;

            // SAFETY: Reads `stream_index` from populated `AVPacket`.
            let stream_idx = unsafe {
                ffi::read_at::<c_int>(self.pkt.cast::<u8>(), ffi::AVPACKET_STREAM_INDEX_OFFSET)
            };
            let Ok(sidx) = usize::try_from(stream_idx) else {
                // SAFETY: Unrefs packet with negative/invalid stream index.
                unsafe { (self.ff.api().av_packet_unref)(self.pkt) };
                continue;
            };
            if let Some(Some(bsf)) = self.bsfs.get_mut(sidx) {
                // SAFETY: Passes `self.pkt` to BSF and always unrefs `self.pkt` afterward.
                let filtered = unsafe {
                    let res = bsf.push_raw_avpacket(self.pkt, sidx, self.limits.max_bytes);
                    (self.ff.api().av_packet_unref)(self.pkt);
                    res
                };
                self.pending.extend(filtered?);
            } else {
                // SAFETY: Copies packet bytes out of `self.pkt` and immediately unrefs it.
                let owned = unsafe {
                    let res = read_owned_packet(self.pkt, sidx, self.limits.max_bytes);
                    (self.ff.api().av_packet_unref)(self.pkt);
                    res
                };
                return Ok(Some(owned?));
            }
        }
    }
}

impl Drop for Demuxer {
    fn drop(&mut self) {
        // SAFETY: Frees owned FFmpeg packet and input format context.
        unsafe {
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.fmt_ctx.is_null() {
                (self.ff.api().avformat_close_input)(&mut self.fmt_ctx);
            }
        }
    }
}

struct MuxStream {
    stream_ptr: *mut ffi::AVStream,
    stream_index: c_int,
    stream_time_base: ffi::AVRational,
}

/// Multi-stream in-process audio + video container muxer backed by staged LGPL `libavformat`.
pub struct Muxer {
    ff: &'static FfmpegNative,
    fmt_ctx: *mut ffi::AVFormatContext,
    pkt: *mut ffi::AVPacket,
    out_path: CString,
    streams: Vec<MuxStream>,
    owns_pb: bool,
    header_written: bool,
    finished: bool,
}

// SAFETY: `Muxer` uniquely owns `fmt_ctx` and `pkt`; `ff` is `&'static`.
unsafe impl Send for Muxer {}

impl Muxer {
    /// Creates an output container muxer targeting `path` (with optional explicit FFmpeg muxer
    /// name such as `"matroska"`, `"webm"`, `"mp4"`, `"ogg"`).
    pub fn create(path: &Path, format_name: Option<&str>) -> Result<Self, ContainerError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| ContainerError::InvalidInput(format!("create_dir_all failed: {e}")))?;
        }
        let ff = FfmpegNative::global()?;
        let c_path = path_to_cstring(path)?;
        let c_fmt = match format_name {
            Some(name) => Some(
                CString::new(name)
                    .map_err(|_| ContainerError::InvalidInput("format_name contains NUL".into()))?,
            ),
            None => None,
        };

        let mut fmt_ctx: *mut ffi::AVFormatContext = null_mut();
        let fmt_ptr = c_fmt.as_ref().map_or(null(), |s| s.as_ptr());
        // SAFETY: Allocates output `AVFormatContext`.
        let rc = unsafe {
            (ff.api().avformat_alloc_output_context2)(
                &mut fmt_ctx,
                null(),
                fmt_ptr,
                c_path.as_ptr(),
            )
        };
        if rc < 0 || fmt_ctx.is_null() {
            return Err(ContainerError::Ffmpeg(format!(
                "avformat_alloc_output_context2 failed ({rc}): {}",
                ff.strerror(rc)
            )));
        }

        // SAFETY: Allocates reusable `AVPacket` for muxing.
        let pkt = unsafe { (ff.api().av_packet_alloc)() };
        if pkt.is_null() {
            // SAFETY: Frees `AVFormatContext` allocated above before returning error.
            unsafe { (ff.api().avformat_free_context)(fmt_ctx) };
            return Err(ContainerError::Ffmpeg(
                "av_packet_alloc returned null".into(),
            ));
        }

        Ok(Self {
            ff,
            fmt_ctx,
            pkt,
            out_path: c_path,
            streams: Vec::new(),
            owns_pb: false,
            header_written: false,
            finished: false,
        })
    }

    /// Returns `true` if the chosen output container requires `AV_CODEC_FLAG_GLOBAL_HEADER`.
    #[must_use]
    pub fn wants_global_header(&self) -> bool {
        // SAFETY: `self.fmt_ctx` is a valid allocated output `AVFormatContext`.
        unsafe {
            let oformat: *const ffi::AVOutputFormat =
                ffi::read_at(self.fmt_ctx.cast::<u8>(), ffi::AVFORMATCTX_OFORMAT_OFFSET);
            if oformat.is_null() {
                false
            } else {
                let oflags: c_int =
                    ffi::read_at(oformat.cast::<u8>(), ffi::AVOUTPUTFORMAT_FLAGS_OFFSET);
                (oflags & ffi::AVFMT_GLOBALHEADER) != 0
            }
        }
    }

    /// Adds a video stream to the container before calling [`Muxer::start`]. Returns its stream index.
    pub fn add_video_stream(
        &mut self,
        config: &VideoStreamConfig,
        extradata: &[u8],
    ) -> Result<usize, ContainerError> {
        if self.header_written {
            return Err(ContainerError::InvalidInput(
                "cannot add streams after Muxer::start()".into(),
            ));
        }
        if config.width == 0 || config.height == 0 {
            return Err(ContainerError::InvalidInput(
                "video stream width and height must be > 0".into(),
            ));
        }
        let width_i32 = c_int::try_from(config.width)
            .map_err(|_| ContainerError::InvalidInput("width exceeds i32::MAX".into()))?;
        let height_i32 = c_int::try_from(config.height)
            .map_err(|_| ContainerError::InvalidInput("height exceeds i32::MAX".into()))?;

        // SAFETY: Allocates a new `AVStream` owned by `self.fmt_ctx`.
        let stream = unsafe { (self.ff.api().avformat_new_stream)(self.fmt_ctx, null()) };
        if stream.is_null() {
            return Err(ContainerError::Ffmpeg(
                "avformat_new_stream returned null".into(),
            ));
        }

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
                num: r.num,
                den: r.den,
            },
        );

        // SAFETY: Populates stream timebase, framerate, and `AVCodecParameters`.
        let stream_index = unsafe {
            let sbase = stream.cast::<u8>();
            ffi::write_at::<ffi::AVRational>(sbase, ffi::AVSTREAM_TIME_BASE_OFFSET, tb);
            ffi::write_at::<ffi::AVRational>(sbase, ffi::AVSTREAM_AVG_FRAME_RATE_OFFSET, fr);
            let sidx: c_int = ffi::read_at(sbase, ffi::AVSTREAM_INDEX_OFFSET);
            let par: *mut ffi::AVCodecParameters =
                ffi::read_at(sbase, ffi::AVSTREAM_CODECPAR_OFFSET);
            if par.is_null() {
                return Err(ContainerError::Ffmpeg("stream->codecpar is null".into()));
            }
            let pbase = par.cast::<u8>();
            ffi::write_at::<c_int>(
                pbase,
                ffi::AVCODECPAR_CODEC_TYPE_OFFSET,
                ffi::AVMEDIA_TYPE_VIDEO,
            );
            ffi::write_at::<c_int>(
                pbase,
                ffi::AVCODECPAR_CODEC_ID_OFFSET,
                codec_to_av_codec_id(CodecId::Video(config.codec)),
            );
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_WIDTH_OFFSET, width_i32);
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_HEIGHT_OFFSET, height_i32);
            let pix_fmt = if config.codec == VideoCodec::Mjpeg {
                ffi::AV_PIX_FMT_YUVJ420P
            } else {
                ffi::AV_PIX_FMT_YUV420P
            };
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_FORMAT_OFFSET, pix_fmt);
            if let Some(kbps) = config.bitrate_kbps {
                ffi::write_at::<i64>(
                    pbase,
                    ffi::AVCODECPAR_BIT_RATE_OFFSET,
                    i64::from(kbps) * 1000,
                );
            }
            if let Some(color) = config.color {
                if let Some(full) = color.full_range {
                    ffi::write_at::<c_int>(
                        pbase,
                        ffi::AVCODECPAR_COLOR_RANGE_OFFSET,
                        if full {
                            ffi::AVCOL_RANGE_JPEG
                        } else {
                            ffi::AVCOL_RANGE_MPEG
                        },
                    );
                }
                if let Some(pri) = color.primaries {
                    ffi::write_at::<c_int>(
                        pbase,
                        ffi::AVCODECPAR_COLOR_PRIMARIES_OFFSET,
                        c_int::from(pri),
                    );
                }
                if let Some(trc) = color.transfer {
                    ffi::write_at::<c_int>(
                        pbase,
                        ffi::AVCODECPAR_COLOR_TRC_OFFSET,
                        c_int::from(trc),
                    );
                }
                if let Some(mat) = color.matrix {
                    ffi::write_at::<c_int>(
                        pbase,
                        ffi::AVCODECPAR_COLOR_SPACE_OFFSET,
                        c_int::from(mat),
                    );
                }
            }
            let effective_ext = if !extradata.is_empty() {
                extradata
            } else {
                &config.extradata
            };
            copy_extradata_into_codecpar(self.ff, par, effective_ext)?;
            sidx
        };

        let idx = self.streams.len();
        self.streams.push(MuxStream {
            stream_ptr: stream,
            stream_index,
            stream_time_base: tb,
        });
        Ok(idx)
    }

    /// Adds an audio stream to the container before calling [`Muxer::start`]. Returns its stream index.
    pub fn add_audio_stream(
        &mut self,
        config: &AudioStreamConfig,
        extradata: &[u8],
    ) -> Result<usize, ContainerError> {
        if self.header_written {
            return Err(ContainerError::InvalidInput(
                "cannot add streams after Muxer::start()".into(),
            ));
        }
        if config.sample_rate == 0 || config.channels == 0 {
            return Err(ContainerError::InvalidInput(
                "audio stream sample_rate and channels must be > 0".into(),
            ));
        }
        let sr_i32 = c_int::try_from(config.sample_rate)
            .map_err(|_| ContainerError::InvalidInput("sample_rate exceeds i32::MAX".into()))?;

        // SAFETY: Allocates a new `AVStream` owned by `self.fmt_ctx`.
        let stream = unsafe { (self.ff.api().avformat_new_stream)(self.fmt_ctx, null()) };
        if stream.is_null() {
            return Err(ContainerError::Ffmpeg(
                "avformat_new_stream returned null".into(),
            ));
        }

        let tb = ffi::AVRational {
            num: 1,
            den: sr_i32,
        };

        // SAFETY: Populates audio `AVStream` and `AVCodecParameters`.
        let stream_index = unsafe {
            let sbase = stream.cast::<u8>();
            ffi::write_at::<ffi::AVRational>(sbase, ffi::AVSTREAM_TIME_BASE_OFFSET, tb);
            let sidx: c_int = ffi::read_at(sbase, ffi::AVSTREAM_INDEX_OFFSET);
            let par: *mut ffi::AVCodecParameters =
                ffi::read_at(sbase, ffi::AVSTREAM_CODECPAR_OFFSET);
            if par.is_null() {
                return Err(ContainerError::Ffmpeg("stream->codecpar is null".into()));
            }
            let pbase = par.cast::<u8>();
            ffi::write_at::<c_int>(
                pbase,
                ffi::AVCODECPAR_CODEC_TYPE_OFFSET,
                ffi::AVMEDIA_TYPE_AUDIO,
            );
            ffi::write_at::<c_int>(
                pbase,
                ffi::AVCODECPAR_CODEC_ID_OFFSET,
                codec_to_av_codec_id(CodecId::Audio(config.codec)),
            );
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_SAMPLE_RATE_OFFSET, sr_i32);
            let av_sample_fmt = match config.codec {
                AudioCodec::PcmF32Le => ffi::AV_SAMPLE_FMT_FLT,
                AudioCodec::Opus | AudioCodec::Vorbis => ffi::AV_SAMPLE_FMT_FLTP,
                _ => match config.sample_format {
                    AudioSampleFormat::U8 => ffi::AV_SAMPLE_FMT_U8,
                    AudioSampleFormat::I16 | AudioSampleFormat::I24 => ffi::AV_SAMPLE_FMT_S16,
                    AudioSampleFormat::I32 => ffi::AV_SAMPLE_FMT_S32,
                    AudioSampleFormat::F32 => ffi::AV_SAMPLE_FMT_FLT,
                },
            };
            ffi::write_at::<c_int>(pbase, ffi::AVCODECPAR_FORMAT_OFFSET, av_sample_fmt);
            let ch_layout_ptr = pbase
                .add(ffi::AVCODECPAR_CH_LAYOUT_OFFSET)
                .cast::<ffi::AVChannelLayout>();
            (self.ff.api().av_channel_layout_default)(ch_layout_ptr, c_int::from(config.channels));
            if let Some(kbps) = config.bitrate_kbps {
                ffi::write_at::<i64>(
                    pbase,
                    ffi::AVCODECPAR_BIT_RATE_OFFSET,
                    i64::from(kbps) * 1000,
                );
            }
            let effective_ext = if !extradata.is_empty() {
                extradata
            } else {
                &config.extradata
            };
            copy_extradata_into_codecpar(self.ff, par, effective_ext)?;
            sidx
        };

        let idx = self.streams.len();
        self.streams.push(MuxStream {
            stream_ptr: stream,
            stream_index,
            stream_time_base: tb,
        });
        Ok(idx)
    }

    /// Opens the output file and writes the container header. Must be called once after adding
    /// all streams and before calling [`Muxer::write_packet`].
    pub fn start(&mut self) -> Result<(), ContainerError> {
        if self.header_written {
            return Err(ContainerError::InvalidInput(
                "Muxer::start() already called".into(),
            ));
        }
        if self.streams.is_empty() {
            return Err(ContainerError::InvalidInput(
                "cannot start muxer with zero streams".into(),
            ));
        }
        // SAFETY: Checks `AVFMT_NOFILE` and opens `AVIOContext` when needed.
        let needs_avio = unsafe {
            let oformat: *const ffi::AVOutputFormat =
                ffi::read_at(self.fmt_ctx.cast::<u8>(), ffi::AVFORMATCTX_OFORMAT_OFFSET);
            if oformat.is_null() {
                true
            } else {
                let oflags: c_int =
                    ffi::read_at(oformat.cast::<u8>(), ffi::AVOUTPUTFORMAT_FLAGS_OFFSET);
                (oflags & ffi::AVFMT_NOFILE) == 0
            }
        };
        if needs_avio {
            let mut pb: *mut ffi::AVIOContext = null_mut();
            // SAFETY: Opens output file for writing and stores `pb` in `self.fmt_ctx->pb`.
            let io_rc = unsafe {
                (self.ff.api().avio_open)(&mut pb, self.out_path.as_ptr(), ffi::AVIO_FLAG_WRITE)
            };
            self.ff.check_rc("avio_open", io_rc)?;
            // SAFETY: `self.fmt_ctx` is a valid allocated output `AVFormatContext`.
            unsafe {
                ffi::write_at::<*mut ffi::AVIOContext>(
                    self.fmt_ctx.cast::<u8>(),
                    ffi::AVFORMATCTX_PB_OFFSET,
                    pb,
                );
            }
            self.owns_pb = true;
        }

        // SAFETY: Writes container header and updates per-stream timebases.
        let hdr_rc = unsafe { (self.ff.api().avformat_write_header)(self.fmt_ctx, null_mut()) };
        self.ff.check_rc("avformat_write_header", hdr_rc)?;
        self.header_written = true;

        for ms in &mut self.streams {
            // SAFETY: `ms.stream_ptr` is owned by `self.fmt_ctx`.
            ms.stream_time_base = unsafe {
                ffi::read_at::<ffi::AVRational>(
                    ms.stream_ptr.cast::<u8>(),
                    ffi::AVSTREAM_TIME_BASE_OFFSET,
                )
            };
        }
        Ok(())
    }

    /// Writes one compressed elementary packet to `stream_index`, rescaling timestamps from
    /// `src_time_base` to the container stream's finalized timebase.
    pub fn write_packet(
        &mut self,
        stream_index: usize,
        pkt: &EncodedPacket<'_>,
        src_time_base: Rational,
    ) -> Result<(), ContainerError> {
        if !self.header_written || self.finished {
            return Err(ContainerError::InvalidInput(
                "Muxer::write_packet requires active started muxer".into(),
            ));
        }
        let ms = self.streams.get(stream_index).ok_or_else(|| {
            ContainerError::InvalidInput(format!("invalid mux stream_index={stream_index}"))
        })?;
        let len_i32 = c_int::try_from(pkt.data.len())
            .map_err(|_| ContainerError::InvalidInput("packet length exceeds i32::MAX".into()))?;
        let src_tb = ffi::AVRational {
            num: src_time_base.num.max(1),
            den: src_time_base.den.max(1),
        };

        // SAFETY: Populates `self.pkt`, rescales timestamps, writes interleaved frame, and unrefs.
        unsafe {
            (self.ff.api().av_packet_unref)(self.pkt);
            let new_rc = (self.ff.api().av_new_packet)(self.pkt, len_i32);
            self.ff.check_rc("av_new_packet", new_rc)?;
            let dst: *mut u8 = ffi::read_at(self.pkt.cast::<u8>(), ffi::AVPACKET_DATA_OFFSET);
            if !pkt.data.is_empty() && !dst.is_null() {
                std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), dst, pkt.data.len());
            }
            let base = self.pkt.cast::<u8>();
            ffi::write_at::<i64>(base, ffi::AVPACKET_PTS_OFFSET, pkt.pts);
            ffi::write_at::<i64>(base, ffi::AVPACKET_DTS_OFFSET, pkt.dts.unwrap_or(pkt.pts));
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
            (self.ff.api().av_packet_rescale_ts)(self.pkt, src_tb, ms.stream_time_base);
            ffi::write_at::<c_int>(base, ffi::AVPACKET_STREAM_INDEX_OFFSET, ms.stream_index);

            let write_rc = (self.ff.api().av_interleaved_write_frame)(self.fmt_ctx, self.pkt);
            (self.ff.api().av_packet_unref)(self.pkt);
            self.ff.check_rc("av_interleaved_write_frame", write_rc)?;
        }
        Ok(())
    }

    /// Writes the container trailer and flushes/closes the underlying output file.
    pub fn finish(mut self) -> Result<(), ContainerError> {
        if !self.header_written {
            return Err(ContainerError::InvalidInput(
                "cannot finish muxer before start()".into(),
            ));
        }
        if self.finished {
            return Ok(());
        }
        // SAFETY: Writes container trailer on started output context.
        let trailer_rc = unsafe { (self.ff.api().av_write_trailer)(self.fmt_ctx) };
        self.ff.check_rc("av_write_trailer", trailer_rc)?;
        self.finished = true;

        if self.owns_pb {
            // SAFETY: Closes owned `AVIOContext` so callers observe flushed bytes immediately.
            let close_rc = unsafe {
                let pb_slot = self
                    .fmt_ctx
                    .cast::<u8>()
                    .add(ffi::AVFORMATCTX_PB_OFFSET)
                    .cast::<*mut ffi::AVIOContext>();
                (self.ff.api().avio_closep)(pb_slot)
            };
            self.owns_pb = false;
            self.ff.check_rc("avio_closep", close_rc)?;
        }
        Ok(())
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        // SAFETY: Releases owned packet, AVIO, and format context.
        unsafe {
            if !self.pkt.is_null() {
                (self.ff.api().av_packet_free)(&mut self.pkt);
            }
            if !self.fmt_ctx.is_null() {
                if self.owns_pb {
                    let pb_slot = self
                        .fmt_ctx
                        .cast::<u8>()
                        .add(ffi::AVFORMATCTX_PB_OFFSET)
                        .cast::<*mut ffi::AVIOContext>();
                    let _ = (self.ff.api().avio_closep)(pb_slot);
                    self.owns_pb = false;
                }
                (self.ff.api().avformat_free_context)(self.fmt_ctx);
                self.fmt_ctx = null_mut();
            }
        }
    }
}
