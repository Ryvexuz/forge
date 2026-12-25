//! Thin dynamic C-ABI loader and safe Rust bridge for staged LGPL FFmpeg 9.1 (`shared/native/ffmpeg-lgpl-9.1`).
//!
//! Resolves the native FFmpeg directory via `foundation::native::NativeLocator` (`NativeLib::Ffmpeg` /
//! `FORGE_FFMPEG_DIR` / `FORGE_NATIVE_ROOT` / `native_ffmpeg_dir` in `forge.toml`), dynamically loads the shared
//! libraries in topological dependency order (`avutil` -> `swresample` -> `swscale` -> `avcodec` -> `avformat`),
//! verifies LGPL-only build configuration (`--enable-gpl` rejected) and exact ABI majors, and exposes
//! safe in-process YUV 4:2:0 encode/mux and demux/decode bridging `VideoFrame`.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use foundation::dynlib::DynLib;
use foundation::native::{NativeError, NativeLib, NativeLocator};

use crate::audio::{AudioBuffer, AudioSampleFormat};
use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

mod resample;

pub(crate) use resample::Pcm16StereoContext;

pub const EXPECTED_AVUTIL_MAJOR: u32 = 61;
pub const EXPECTED_AVCODEC_MAJOR: u32 = 63;
pub const EXPECTED_AVFORMAT_MAJOR: u32 = 63;
pub const EXPECTED_SWSCALE_MAJOR: u32 = 10;
pub const EXPECTED_SWRESAMPLE_MAJOR: u32 = 7;

// Compatibility aliases for callers importing `MIN_*_MAJOR`.
pub const MIN_AVUTIL_MAJOR: u32 = EXPECTED_AVUTIL_MAJOR;
pub const MIN_AVCODEC_MAJOR: u32 = EXPECTED_AVCODEC_MAJOR;
pub const MIN_AVFORMAT_MAJOR: u32 = EXPECTED_AVFORMAT_MAJOR;
pub const MIN_SWSCALE_MAJOR: u32 = EXPECTED_SWSCALE_MAJOR;
pub const MIN_SWRESAMPLE_MAJOR: u32 = EXPECTED_SWRESAMPLE_MAJOR;

const GPL_FORBIDDEN_ENCODERS: &[&str] = &[
    "libx264",
    "libx264rgb",
    "libx265",
    "libxavs2",
    "libxvid",
    "x264",
    "x265",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfmpegError {
    Locator(String),
    MissingDirectory {
        path: PathBuf,
        reason: String,
    },
    LibraryLoad {
        library: String,
        path: PathBuf,
        detail: String,
    },
    MissingSymbol {
        library: String,
        symbol: &'static str,
    },
    GplBuildRejected {
        configuration: String,
        license: String,
    },
    UnsupportedVersion {
        library: &'static str,
        actual: FfmpegVersion,
        expected_major: u32,
    },
    InvalidInput(String),
    LimitsExceeded(String),
    FfmpegCall {
        op: &'static str,
        code: i32,
        detail: String,
    },
    StructLayoutCheckFailed {
        include_dir: PathBuf,
        reason: String,
    },
}

impl fmt::Display for FfmpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locator(msg) => write!(f, "FFmpeg native locator error: {msg}"),
            Self::MissingDirectory { path, reason } => {
                write!(
                    f,
                    "FFmpeg native directory missing/invalid at {}: {reason}",
                    path.display()
                )
            }
            Self::LibraryLoad {
                library,
                path,
                detail,
            } => write!(
                f,
                "failed to load FFmpeg shared library {library} from {}: {detail}",
                path.display()
            ),
            Self::MissingSymbol { library, symbol } => {
                write!(f, "missing FFmpeg C-ABI symbol `{symbol}` in {library}")
            }
            Self::GplBuildRejected {
                configuration,
                license,
            } => write!(
                f,
                "GPL FFmpeg build rejected by ADR 0003/0005 policy (license=`{license}`, config=`{configuration}`)"
            ),
            Self::UnsupportedVersion {
                library,
                actual,
                expected_major,
            } => write!(
                f,
                "unsupported {library} version {actual} (expected major == {expected_major})"
            ),
            Self::InvalidInput(msg) => write!(f, "FFmpeg invalid input: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "FFmpeg DecodeLimits exceeded: {msg}"),
            Self::FfmpegCall { op, code, detail } => {
                write!(f, "FFmpeg call `{op}` failed ({code}): {detail}")
            }
            Self::StructLayoutCheckFailed {
                include_dir,
                reason,
            } => write!(
                f,
                "FFmpeg C-ABI struct layout check failed for {}: {reason}",
                include_dir.display()
            ),
        }
    }
}

impl std::error::Error for FfmpegError {}

impl From<NativeError> for FfmpegError {
    fn from(err: NativeError) -> Self {
        Self::Locator(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FfmpegVersion {
    pub major: u32,
    pub minor: u32,
    pub micro: u32,
}

impl FfmpegVersion {
    #[must_use]
    pub const fn from_av_version_int(v: u32) -> Self {
        Self {
            major: v >> 16,
            minor: (v >> 8) & 0xFF,
            micro: v & 0xFF,
        }
    }
}

impl fmt::Display for FfmpegVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.micro)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegLibraryVersions {
    pub avutil: FfmpegVersion,
    pub avcodec: FfmpegVersion,
    pub avformat: FfmpegVersion,
    pub swscale: FfmpegVersion,
    pub swresample: FfmpegVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegLibraryInfo {
    pub root_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub versions: FfmpegLibraryVersions,
    pub configuration: String,
    pub license: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodeConfig {
    pub codec_name: String,
    pub container_format: Option<String>,
    pub fps: u32,
    pub gop_size: u32,
}

impl Default for EncodeConfig {
    fn default() -> Self {
        Self {
            codec_name: "ffv1".to_string(),
            container_format: Some("matroska".to_string()),
            fps: 30,
            gop_size: 1,
        }
    }
}

/// Configuration for in-process audio encoding/muxing via LGPL FFmpeg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEncodeConfig {
    pub codec_name: String,
    pub container_format: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_kbps: Option<u32>,
}

impl Default for AudioEncodeConfig {
    fn default() -> Self {
        Self {
            codec_name: "flac".to_string(),
            container_format: Some("matroska".to_string()),
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: None,
        }
    }
}

// ============================================================================
// Shared dynamic loader via `foundation::dynlib::DynLib`
// ============================================================================

mod dynload {
    use super::*;

    pub struct SharedLibrary {
        inner: DynLib,
        pub name: &'static str,
    }

    impl SharedLibrary {
        pub fn open(lib_name: &'static str, path: &Path) -> Result<Self, FfmpegError> {
            let inner = DynLib::open_path(path).map_err(|e| FfmpegError::LibraryLoad {
                library: lib_name.to_string(),
                path: path.to_path_buf(),
                detail: e.to_string(),
            })?;
            Ok(Self {
                inner,
                name: lib_name,
            })
        }

        pub unsafe fn symbol<T: Copy>(&self, sym_name: &'static str) -> Result<T, FfmpegError> {
            // SAFETY: Caller guarantees `T` matches the exported C function signature.
            unsafe { self.inner.symbol_str(sym_name) }.map_err(|_| FfmpegError::MissingSymbol {
                library: self.name.to_string(),
                symbol: sym_name,
            })
        }
    }
}

// ============================================================================
// Exact FFmpeg 9.1 C-ABI definitions & verified 64-bit struct field offsets
// Verified directly against shared/native/ffmpeg-lgpl-9.1/include/libav*/*.h
// ============================================================================

/// What a file of our own does for FFmpeg.
type ReadPacket = unsafe extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
type WritePacket = unsafe extern "C" fn(*mut c_void, *const u8, c_int) -> c_int;
type Seek = unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64;

pub(crate) mod ffi {
    use super::*;

    #[cfg(not(target_pointer_width = "64"))]
    compile_error!("ffmpeg_native verified struct field offsets assume 64-bit pointer width");

    pub enum AVCodec {}
    pub enum AVCodecContext {}
    pub enum AVCodecParameters {}
    pub enum AVDictionary {}
    pub enum AVFormatContext {}
    pub enum AVFrame {}
    pub enum AVIOContext {}
    pub enum AVOutputFormat {}
    pub enum AVInputFormat {}
    pub enum AVPacket {}
    pub enum AVStream {}
    pub enum AVBitStreamFilter {}
    pub enum AVBSFContext {}
    pub enum SwsContext {}
    pub enum SwrContext {}

    /// `libavutil/rational.h:58` (`sizeof(AVRational) == 8`)
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AVRational {
        pub num: c_int,
        pub den: c_int,
    }

    /// `libavutil/channel_layout.h` (`sizeof(AVChannelLayout) == 24`, 8-byte aligned)
    #[repr(C, align(8))]
    #[derive(Debug, Clone, Copy)]
    pub struct AVChannelLayout {
        pub raw: [u8; 24],
    }

    impl AVChannelLayout {
        pub const fn zeroed() -> Self {
            Self { raw: [0; 24] }
        }
    }

    // `libavutil/pixfmt.h`
    pub const AV_PIX_FMT_YUV420P: c_int = 0;
    pub const AV_PIX_FMT_YUVJ420P: c_int = 12;
    pub const SWS_BILINEAR: c_int = 2;
    // `libavutil/avutil.h:200`
    pub const AVMEDIA_TYPE_VIDEO: c_int = 0;
    pub const AVMEDIA_TYPE_AUDIO: c_int = 1;
    // `libavformat/avio.h:631`
    pub const AVIO_FLAG_WRITE: c_int = 2;
    // `libavformat/avformat.h:490, 499`
    pub const AVFMT_NOFILE: c_int = 0x0001;
    pub const AVFMT_GLOBALHEADER: c_int = 0x0040;
    // `libavcodec/avcodec.h:318`
    pub const AV_CODEC_FLAG_GLOBAL_HEADER: c_int = 1 << 22;
    pub const AV_CODEC_CONFIG_SAMPLE_FORMAT: c_int = 3;
    // `libavcodec/packet.h` / `libavcodec/defs.h`
    pub const AV_PKT_FLAG_KEY: c_int = 1;
    pub const AV_INPUT_BUFFER_PADDING_SIZE: usize = 64;
    // `libavformat/avformat.h` (`av_seek_frame` flags)
    pub const AVSEEK_FLAG_BACKWARD: c_int = 1;
    // `libavutil/avutil.h` (`AV_TIME_BASE`, microseconds)
    pub const AV_TIME_BASE: i64 = 1_000_000;
    // `libavutil/avutil.h:247`
    pub const AV_NOPTS_VALUE: i64 = i64::MIN;
    // `libavutil/error.h:57` (-MKTAG('E','O','F',' '))
    pub const AVERROR_EOF: c_int = -541_478_725;
    // `libavutil/error.h:41` (-EAGAIN)
    #[cfg(target_os = "macos")]
    pub const AVERROR_EAGAIN: c_int = -35;
    #[cfg(not(target_os = "macos"))]
    pub const AVERROR_EAGAIN: c_int = -11;

    // `libavutil/samplefmt.h`
    pub const AV_SAMPLE_FMT_U8: c_int = 0;
    pub const AV_SAMPLE_FMT_S16: c_int = 1;
    pub const AV_SAMPLE_FMT_S32: c_int = 2;
    pub const AV_SAMPLE_FMT_FLT: c_int = 3;
    pub const AV_SAMPLE_FMT_DBL: c_int = 4;
    pub const AV_SAMPLE_FMT_U8P: c_int = 5;
    pub const AV_SAMPLE_FMT_S16P: c_int = 6;
    pub const AV_SAMPLE_FMT_S32P: c_int = 7;
    pub const AV_SAMPLE_FMT_FLTP: c_int = 8;
    pub const AV_SAMPLE_FMT_DBLP: c_int = 9;

    // `libavcodec/codec_id.h`
    pub const AV_CODEC_ID_MJPEG: c_int = 7;
    pub const AV_CODEC_ID_H264: c_int = 27;
    pub const AV_CODEC_ID_FFV1: c_int = 33;
    pub const AV_CODEC_ID_VP8: c_int = 139;
    pub const AV_CODEC_ID_VP9: c_int = 166;
    pub const AV_CODEC_ID_HEVC: c_int = 172;
    pub const AV_CODEC_ID_AV1: c_int = 222;
    pub const AV_CODEC_ID_PCM_S16LE: c_int = 65_536;
    pub const AV_CODEC_ID_PCM_F32LE: c_int = 65_557;
    pub const AV_CODEC_ID_AAC: c_int = 86_018;
    pub const AV_CODEC_ID_VORBIS: c_int = 86_021;
    pub const AV_CODEC_ID_FLAC: c_int = 86_028;
    pub const AV_CODEC_ID_OPUS: c_int = 86_076;

    // `libavutil/pixfmt.h` colorimetry
    pub const AVCOL_RANGE_MPEG: c_int = 1;
    pub const AVCOL_RANGE_JPEG: c_int = 2;

    // Verified 64-bit offsets from shared/native/ffmpeg-lgpl-9.1/include/:
    // libavutil/channel_layout.h (AVChannelLayout)
    pub const AVCHLAYOUT_NB_CHANNELS_OFFSET: usize = 4;

    // libavutil/frame.h:479 (AVFrame)
    pub const AVFRAME_DATA_OFFSET: usize = 0;
    pub const AVFRAME_LINESIZE_OFFSET: usize = 64;
    pub const AVFRAME_EXTENDED_DATA_OFFSET: usize = 96;
    pub const AVFRAME_WIDTH_OFFSET: usize = 104;
    pub const AVFRAME_HEIGHT_OFFSET: usize = 108;
    pub const AVFRAME_NB_SAMPLES_OFFSET: usize = 112;
    pub const AVFRAME_FORMAT_OFFSET: usize = 116;
    pub const AVFRAME_PTS_OFFSET: usize = 136;
    pub const AVFRAME_SAMPLE_RATE_OFFSET: usize = 180;
    pub const AVFRAME_COLOR_RANGE_OFFSET: usize = 280;
    pub const AVFRAME_COLOR_PRIMARIES_OFFSET: usize = 284;
    pub const AVFRAME_COLOR_TRC_OFFSET: usize = 288;
    pub const AVFRAME_COLORSPACE_OFFSET: usize = 292;
    pub const AVFRAME_CH_LAYOUT_OFFSET: usize = 384;

    // libavcodec/packet.h:587 (AVPacket)
    pub const AVPACKET_PTS_OFFSET: usize = 8;
    pub const AVPACKET_DTS_OFFSET: usize = 16;
    pub const AVPACKET_DATA_OFFSET: usize = 24;
    pub const AVPACKET_SIZE_OFFSET: usize = 32;
    pub const AVPACKET_STREAM_INDEX_OFFSET: usize = 36;
    pub const AVPACKET_FLAGS_OFFSET: usize = 40;
    pub const AVPACKET_DURATION_OFFSET: usize = 64;

    // libavcodec/avcodec.h:443 (AVCodecContext)
    pub const AVCODECCTX_BIT_RATE_OFFSET: usize = 56;
    pub const AVCODECCTX_FLAGS_OFFSET: usize = 64;
    pub const AVCODECCTX_EXTRADATA_OFFSET: usize = 72;
    pub const AVCODECCTX_EXTRADATA_SIZE_OFFSET: usize = 80;
    pub const AVCODECCTX_TIME_BASE_OFFSET: usize = 84;
    pub const AVCODECCTX_FRAMERATE_OFFSET: usize = 100;
    pub const AVCODECCTX_WIDTH_OFFSET: usize = 112;
    pub const AVCODECCTX_HEIGHT_OFFSET: usize = 116;
    pub const AVCODECCTX_PIX_FMT_OFFSET: usize = 136;
    pub const AVCODECCTX_GOP_SIZE_OFFSET: usize = 332;
    pub const AVCODECCTX_SAMPLE_RATE_OFFSET: usize = 344;
    pub const AVCODECCTX_SAMPLE_FMT_OFFSET: usize = 348;
    pub const AVCODECCTX_CH_LAYOUT_OFFSET: usize = 352;
    pub const AVCODECCTX_FRAME_SIZE_OFFSET: usize = 376;

    // libavcodec/codec_par.h:49 (AVCodecParameters)
    pub const AVCODECPAR_CODEC_TYPE_OFFSET: usize = 0;
    pub const AVCODECPAR_CODEC_ID_OFFSET: usize = 4;
    pub const AVCODECPAR_EXTRADATA_OFFSET: usize = 16;
    pub const AVCODECPAR_EXTRADATA_SIZE_OFFSET: usize = 24;
    pub const AVCODECPAR_FORMAT_OFFSET: usize = 44;
    pub const AVCODECPAR_BIT_RATE_OFFSET: usize = 48;
    pub const AVCODECPAR_WIDTH_OFFSET: usize = 72;
    pub const AVCODECPAR_HEIGHT_OFFSET: usize = 76;
    pub const AVCODECPAR_COLOR_RANGE_OFFSET: usize = 100;
    pub const AVCODECPAR_COLOR_PRIMARIES_OFFSET: usize = 104;
    pub const AVCODECPAR_COLOR_TRC_OFFSET: usize = 108;
    pub const AVCODECPAR_COLOR_SPACE_OFFSET: usize = 112;
    pub const AVCODECPAR_CH_LAYOUT_OFFSET: usize = 128;
    pub const AVCODECPAR_SAMPLE_RATE_OFFSET: usize = 152;
    pub const AVCODECPAR_FRAME_SIZE_OFFSET: usize = 160;

    // libavcodec/bsf.h (AVBSFContext)
    pub const AVBSFCTX_PAR_IN_OFFSET: usize = 24;
    pub const AVBSFCTX_PAR_OUT_OFFSET: usize = 32;
    pub const AVBSFCTX_TIME_BASE_IN_OFFSET: usize = 40;
    pub const AVBSFCTX_TIME_BASE_OUT_OFFSET: usize = 48;

    // libavformat/avformat.h (AVInputFormat / AVOutputFormat)
    pub const AVINPUTFORMAT_NAME_OFFSET: usize = 0;
    pub const AVOUTPUTFORMAT_FLAGS_OFFSET: usize = 44;

    // libavformat/avformat.h:770 (AVStream)
    pub const AVSTREAM_INDEX_OFFSET: usize = 8;
    pub const AVSTREAM_CODECPAR_OFFSET: usize = 16;
    pub const AVSTREAM_TIME_BASE_OFFSET: usize = 32;
    pub const AVSTREAM_DURATION_OFFSET: usize = 48;
    pub const AVSTREAM_NB_FRAMES_OFFSET: usize = 56;
    pub const AVSTREAM_AVG_FRAME_RATE_OFFSET: usize = 88;

    // libavformat/avio.h (AVIOContext)
    pub const AVIOCONTEXT_BUFFER_OFFSET: usize = 8;

    // libavformat/avformat.h:1403 (AVFormatContext)
    pub const AVFORMATCTX_IFORMAT_OFFSET: usize = 8;
    pub const AVFORMATCTX_OFORMAT_OFFSET: usize = 16;
    pub const AVFORMATCTX_PB_OFFSET: usize = 32;
    pub const AVFORMATCTX_NB_STREAMS_OFFSET: usize = 44;
    pub const AVFORMATCTX_STREAMS_OFFSET: usize = 48;
    pub const AVFORMATCTX_DURATION_OFFSET: usize = 104;

    #[inline]
    pub unsafe fn read_at<T: Copy>(base: *const u8, byte_offset: usize) -> T {
        // SAFETY: Caller ensures `base` points to an initialized FFmpeg C struct and `byte_offset` is valid.
        unsafe { std::ptr::read_unaligned(base.add(byte_offset).cast::<T>()) }
    }

    #[inline]
    pub unsafe fn write_at<T: Copy>(base: *mut u8, byte_offset: usize, val: T) {
        // SAFETY: Caller ensures `base` points to a mutable FFmpeg C struct and `byte_offset` is valid.
        unsafe { std::ptr::write_unaligned(base.add(byte_offset).cast::<T>(), val) }
    }
}

pub(crate) struct FfmpegApi {
    // avutil-61
    pub avutil_version: unsafe extern "C" fn() -> c_uint,
    pub avutil_configuration: unsafe extern "C" fn() -> *const c_char,
    pub avutil_license: unsafe extern "C" fn() -> *const c_char,
    pub av_version_info: unsafe extern "C" fn() -> *const c_char,
    pub av_strerror:
        unsafe extern "C" fn(errnum: c_int, errbuf: *mut c_char, errbuf_size: usize) -> c_int,
    pub av_opt_set: unsafe extern "C" fn(
        obj: *mut c_void,
        name: *const c_char,
        val: *const c_char,
        search_flags: c_int,
    ) -> c_int,
    pub av_mallocz: unsafe extern "C" fn(size: usize) -> *mut c_void,
    pub av_free: unsafe extern "C" fn(ptr: *mut c_void),
    pub av_channel_layout_default:
        unsafe extern "C" fn(ch_layout: *mut ffi::AVChannelLayout, nb_channels: c_int),
    pub av_channel_layout_copy: unsafe extern "C" fn(
        dst: *mut ffi::AVChannelLayout,
        src: *const ffi::AVChannelLayout,
    ) -> c_int,
    pub av_channel_layout_uninit: unsafe extern "C" fn(ch_layout: *mut ffi::AVChannelLayout),
    pub av_frame_alloc: unsafe extern "C" fn() -> *mut ffi::AVFrame,
    pub av_frame_get_buffer: unsafe extern "C" fn(frame: *mut ffi::AVFrame, align: c_int) -> c_int,
    pub av_frame_make_writable: unsafe extern "C" fn(frame: *mut ffi::AVFrame) -> c_int,
    pub av_frame_unref: unsafe extern "C" fn(frame: *mut ffi::AVFrame),
    pub av_frame_free: unsafe extern "C" fn(frame: *mut *mut ffi::AVFrame),

    // swresample-7 / swscale-10
    pub swresample_version: unsafe extern "C" fn() -> c_uint,
    pub swr_alloc_set_opts2: unsafe extern "C" fn(
        ps: *mut *mut ffi::SwrContext,
        out_ch_layout: *const ffi::AVChannelLayout,
        out_sample_fmt: c_int,
        out_sample_rate: c_int,
        in_ch_layout: *const ffi::AVChannelLayout,
        in_sample_fmt: c_int,
        in_sample_rate: c_int,
        log_offset: c_int,
        log_ctx: *mut c_void,
    ) -> c_int,
    pub swr_init: unsafe extern "C" fn(s: *mut ffi::SwrContext) -> c_int,
    pub swr_convert: unsafe extern "C" fn(
        s: *mut ffi::SwrContext,
        out: *const *mut u8,
        out_count: c_int,
        in_buf: *const *const u8,
        in_count: c_int,
    ) -> c_int,
    pub swr_get_out_samples:
        unsafe extern "C" fn(s: *mut ffi::SwrContext, in_samples: c_int) -> c_int,
    pub swr_free: unsafe extern "C" fn(s: *mut *mut ffi::SwrContext),
    pub swscale_version: unsafe extern "C" fn() -> c_uint,
    pub sws_get_context: unsafe extern "C" fn(
        src_w: c_int,
        src_h: c_int,
        src_format: c_int,
        dst_w: c_int,
        dst_h: c_int,
        dst_format: c_int,
        flags: c_int,
        src_filter: *mut c_void,
        dst_filter: *mut c_void,
        param: *const f64,
    ) -> *mut ffi::SwsContext,
    pub sws_scale: unsafe extern "C" fn(
        c: *mut ffi::SwsContext,
        src_slice: *const *const u8,
        src_stride: *const c_int,
        src_slice_y: c_int,
        src_slice_h: c_int,
        dst: *const *mut u8,
        dst_stride: *const c_int,
    ) -> c_int,
    pub sws_free_context: unsafe extern "C" fn(sws_context: *mut ffi::SwsContext),

    // avcodec-63
    pub avcodec_version: unsafe extern "C" fn() -> c_uint,
    pub avcodec_configuration: unsafe extern "C" fn() -> *const c_char,
    pub avcodec_find_encoder_by_name:
        unsafe extern "C" fn(name: *const c_char) -> *const ffi::AVCodec,
    pub avcodec_find_decoder: unsafe extern "C" fn(id: c_int) -> *const ffi::AVCodec,
    pub avcodec_find_decoder_by_name:
        unsafe extern "C" fn(name: *const c_char) -> *const ffi::AVCodec,
    pub avcodec_get_supported_config: unsafe extern "C" fn(
        avctx: *const ffi::AVCodecContext,
        codec: *const ffi::AVCodec,
        config: c_int,
        flags: c_uint,
        out_configs: *mut *const c_void,
        out_num_configs: *mut c_int,
    ) -> c_int,
    pub avcodec_alloc_context3:
        unsafe extern "C" fn(codec: *const ffi::AVCodec) -> *mut ffi::AVCodecContext,
    pub avcodec_open2: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        codec: *const ffi::AVCodec,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    pub avcodec_free_context: unsafe extern "C" fn(avctx: *mut *mut ffi::AVCodecContext),
    pub avcodec_parameters_from_context: unsafe extern "C" fn(
        par: *mut ffi::AVCodecParameters,
        codec: *const ffi::AVCodecContext,
    ) -> c_int,
    pub avcodec_parameters_to_context: unsafe extern "C" fn(
        codec: *mut ffi::AVCodecContext,
        par: *const ffi::AVCodecParameters,
    ) -> c_int,
    pub avcodec_parameters_copy: unsafe extern "C" fn(
        dst: *mut ffi::AVCodecParameters,
        src: *const ffi::AVCodecParameters,
    ) -> c_int,
    pub avcodec_send_frame:
        unsafe extern "C" fn(avctx: *mut ffi::AVCodecContext, frame: *const ffi::AVFrame) -> c_int,
    pub avcodec_receive_packet:
        unsafe extern "C" fn(avctx: *mut ffi::AVCodecContext, avpkt: *mut ffi::AVPacket) -> c_int,
    pub avcodec_send_packet:
        unsafe extern "C" fn(avctx: *mut ffi::AVCodecContext, avpkt: *const ffi::AVPacket) -> c_int,
    pub avcodec_receive_frame:
        unsafe extern "C" fn(avctx: *mut ffi::AVCodecContext, frame: *mut ffi::AVFrame) -> c_int,
    pub av_packet_alloc: unsafe extern "C" fn() -> *mut ffi::AVPacket,
    pub av_new_packet: unsafe extern "C" fn(pkt: *mut ffi::AVPacket, size: c_int) -> c_int,
    pub av_packet_unref: unsafe extern "C" fn(pkt: *mut ffi::AVPacket),
    pub av_packet_free: unsafe extern "C" fn(pkt: *mut *mut ffi::AVPacket),
    pub av_packet_rescale_ts: unsafe extern "C" fn(
        pkt: *mut ffi::AVPacket,
        tb_src: ffi::AVRational,
        tb_dst: ffi::AVRational,
    ),
    pub av_bsf_get_by_name:
        unsafe extern "C" fn(name: *const c_char) -> *const ffi::AVBitStreamFilter,
    pub av_bsf_alloc: unsafe extern "C" fn(
        filter: *const ffi::AVBitStreamFilter,
        ctx: *mut *mut ffi::AVBSFContext,
    ) -> c_int,
    pub av_bsf_init: unsafe extern "C" fn(ctx: *mut ffi::AVBSFContext) -> c_int,
    pub av_bsf_send_packet:
        unsafe extern "C" fn(ctx: *mut ffi::AVBSFContext, pkt: *mut ffi::AVPacket) -> c_int,
    pub av_bsf_receive_packet:
        unsafe extern "C" fn(ctx: *mut ffi::AVBSFContext, pkt: *mut ffi::AVPacket) -> c_int,
    pub av_bsf_free: unsafe extern "C" fn(ctx: *mut *mut ffi::AVBSFContext),
    pub av_bsf_flush: unsafe extern "C" fn(ctx: *mut ffi::AVBSFContext),

    // avformat-63
    pub avformat_version: unsafe extern "C" fn() -> c_uint,
    pub avformat_configuration: unsafe extern "C" fn() -> *const c_char,
    pub avformat_alloc_context: unsafe extern "C" fn() -> *mut ffi::AVFormatContext,
    pub avio_alloc_context: unsafe extern "C" fn(
        buffer: *mut u8,
        buffer_size: c_int,
        write_flag: c_int,
        opaque: *mut c_void,
        read_packet: Option<ReadPacket>,
        write_packet: Option<WritePacket>,
        seek: Option<Seek>,
    ) -> *mut ffi::AVIOContext,
    pub avio_context_free: unsafe extern "C" fn(s: *mut *mut ffi::AVIOContext),
    pub avformat_alloc_output_context2: unsafe extern "C" fn(
        ctx: *mut *mut ffi::AVFormatContext,
        oformat: *const ffi::AVOutputFormat,
        format_name: *const c_char,
        filename: *const c_char,
    ) -> c_int,
    pub avformat_new_stream: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        c: *const ffi::AVCodec,
    ) -> *mut ffi::AVStream,
    pub avio_open: unsafe extern "C" fn(
        s: *mut *mut ffi::AVIOContext,
        url: *const c_char,
        flags: c_int,
    ) -> c_int,
    pub avio_closep: unsafe extern "C" fn(s: *mut *mut ffi::AVIOContext) -> c_int,
    pub avformat_write_header: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    pub av_interleaved_write_frame:
        unsafe extern "C" fn(s: *mut ffi::AVFormatContext, pkt: *mut ffi::AVPacket) -> c_int,
    pub av_write_trailer: unsafe extern "C" fn(s: *mut ffi::AVFormatContext) -> c_int,
    pub avformat_open_input: unsafe extern "C" fn(
        ps: *mut *mut ffi::AVFormatContext,
        url: *const c_char,
        fmt: *const ffi::AVInputFormat,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    pub avformat_find_stream_info: unsafe extern "C" fn(
        ic: *mut ffi::AVFormatContext,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    pub av_find_best_stream: unsafe extern "C" fn(
        ic: *mut ffi::AVFormatContext,
        media_type: c_int,
        wanted_stream_nb: c_int,
        related_stream: c_int,
        decoder_ret: *mut *const ffi::AVCodec,
        flags: c_int,
    ) -> c_int,
    pub av_read_frame:
        unsafe extern "C" fn(s: *mut ffi::AVFormatContext, pkt: *mut ffi::AVPacket) -> c_int,
    pub av_seek_frame: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        stream_index: c_int,
        timestamp: i64,
        flags: c_int,
    ) -> c_int,
    pub avformat_close_input: unsafe extern "C" fn(s: *mut *mut ffi::AVFormatContext),
    pub avformat_free_context: unsafe extern "C" fn(s: *mut ffi::AVFormatContext),
}

/// Dynamically loaded handle to the staged LGPL FFmpeg 9.1 shared libraries.
pub struct FfmpegNative {
    // Field order matters for Drop: unload reverse of topological load order
    // (avformat -> avcodec -> swscale -> swresample -> avutil).
    _avformat: dynload::SharedLibrary,
    _avcodec: dynload::SharedLibrary,
    _swscale: dynload::SharedLibrary,
    _swresample: dynload::SharedLibrary,
    _avutil: dynload::SharedLibrary,
    api: FfmpegApi,
    info: FfmpegLibraryInfo,
}

static GLOBAL_FFMPEG: OnceLock<FfmpegNative> = OnceLock::new();

#[cfg(windows)]
const LIB_FILENAMES: [&str; 5] = [
    "avutil-61.dll",
    "swresample-7.dll",
    "swscale-10.dll",
    "avcodec-63.dll",
    "avformat-63.dll",
];

#[cfg(target_os = "linux")]
const LIB_FILENAMES: [&str; 5] = [
    "libavutil.so.61",
    "libswresample.so.7",
    "libswscale.so.10",
    "libavcodec.so.63",
    "libavformat.so.63",
];

#[cfg(target_os = "macos")]
const LIB_FILENAMES: [&str; 5] = [
    "libavutil.61.dylib",
    "libswresample.7.dylib",
    "libswscale.10.dylib",
    "libavcodec.63.dylib",
    "libavformat.63.dylib",
];

#[cfg(windows)]
const LIB_SUBDIR_CANDIDATES: &[&str] = &["bin", "lib", ""];

#[cfg(not(windows))]
const LIB_SUBDIR_CANDIDATES: &[&str] = &["lib", "bin", ""];

fn resolve_lib_dir(root_dir: &Path) -> Result<(PathBuf, Vec<PathBuf>), FfmpegError> {
    if root_dir.as_os_str().is_empty() || !root_dir.is_dir() {
        return Err(FfmpegError::MissingDirectory {
            path: root_dir.to_path_buf(),
            reason: "directory does not exist".to_string(),
        });
    }

    let mut first_partial: Option<(PathBuf, &'static str)> = None;
    for sub in LIB_SUBDIR_CANDIDATES {
        let candidate_dir = if sub.is_empty() {
            root_dir.to_path_buf()
        } else {
            root_dir.join(sub)
        };
        if !candidate_dir.is_dir() {
            continue;
        }
        let mut paths = Vec::with_capacity(LIB_FILENAMES.len());
        let mut missing_name: Option<&'static str> = None;
        for fname in LIB_FILENAMES {
            let lib_path = candidate_dir.join(fname);
            if lib_path.is_file() {
                paths.push(lib_path);
            } else {
                missing_name = Some(fname);
                break;
            }
        }
        if let Some(fname) = missing_name {
            if first_partial.is_none() {
                first_partial = Some((candidate_dir.join(fname), fname));
            }
            continue;
        }
        return Ok((candidate_dir, paths));
    }

    if let Some((missing_path, fname)) = first_partial {
        return Err(FfmpegError::MissingDirectory {
            path: missing_path,
            reason: format!(
                "missing required FFmpeg library `{fname}` (searched {LIB_SUBDIR_CANDIDATES:?} under {})",
                root_dir.display()
            ),
        });
    }

    Err(FfmpegError::MissingDirectory {
        path: root_dir.to_path_buf(),
        reason: format!("missing library directory (searched {LIB_SUBDIR_CANDIDATES:?})"),
    })
}

const REQUIRED_FFMPEG_HEADERS: &[&str] = &[
    "libavutil/frame.h",
    "libavutil/channel_layout.h",
    "libavcodec/packet.h",
    "libavcodec/avcodec.h",
    "libavcodec/codec_id.h",
    "libavcodec/codec_par.h",
    "libavcodec/bsf.h",
    "libavformat/avformat.h",
    "libswscale/swscale.h",
];

fn expected_struct_layout_entries() -> Vec<(&'static str, i64)> {
    vec![
        (
            "sizeof(AVRational)",
            std::mem::size_of::<ffi::AVRational>() as i64,
        ),
        (
            "sizeof(AVChannelLayout)",
            std::mem::size_of::<ffi::AVChannelLayout>() as i64,
        ),
        ("AV_PIX_FMT_YUV420P", i64::from(ffi::AV_PIX_FMT_YUV420P)),
        ("AV_PIX_FMT_YUVJ420P", i64::from(ffi::AV_PIX_FMT_YUVJ420P)),
        ("SWS_BILINEAR", i64::from(ffi::SWS_BILINEAR)),
        ("AVMEDIA_TYPE_VIDEO", i64::from(ffi::AVMEDIA_TYPE_VIDEO)),
        ("AVMEDIA_TYPE_AUDIO", i64::from(ffi::AVMEDIA_TYPE_AUDIO)),
        ("AVIO_FLAG_WRITE", i64::from(ffi::AVIO_FLAG_WRITE)),
        ("AVFMT_NOFILE", i64::from(ffi::AVFMT_NOFILE)),
        ("AVFMT_GLOBALHEADER", i64::from(ffi::AVFMT_GLOBALHEADER)),
        (
            "AV_CODEC_FLAG_GLOBAL_HEADER",
            i64::from(ffi::AV_CODEC_FLAG_GLOBAL_HEADER),
        ),
        (
            "AV_CODEC_CONFIG_SAMPLE_FORMAT",
            i64::from(ffi::AV_CODEC_CONFIG_SAMPLE_FORMAT),
        ),
        ("AV_PKT_FLAG_KEY", i64::from(ffi::AV_PKT_FLAG_KEY)),
        (
            "AV_INPUT_BUFFER_PADDING_SIZE",
            ffi::AV_INPUT_BUFFER_PADDING_SIZE as i64,
        ),
        ("AV_NOPTS_VALUE", ffi::AV_NOPTS_VALUE),
        ("AVSEEK_FLAG_BACKWARD", i64::from(ffi::AVSEEK_FLAG_BACKWARD)),
        ("AV_TIME_BASE", ffi::AV_TIME_BASE),
        ("AVERROR_EOF", i64::from(ffi::AVERROR_EOF)),
        ("AVERROR_EAGAIN", i64::from(ffi::AVERROR_EAGAIN)),
        ("AV_SAMPLE_FMT_U8", i64::from(ffi::AV_SAMPLE_FMT_U8)),
        ("AV_SAMPLE_FMT_S16", i64::from(ffi::AV_SAMPLE_FMT_S16)),
        ("AV_SAMPLE_FMT_S32", i64::from(ffi::AV_SAMPLE_FMT_S32)),
        ("AV_SAMPLE_FMT_FLT", i64::from(ffi::AV_SAMPLE_FMT_FLT)),
        ("AV_SAMPLE_FMT_DBL", i64::from(ffi::AV_SAMPLE_FMT_DBL)),
        ("AV_SAMPLE_FMT_U8P", i64::from(ffi::AV_SAMPLE_FMT_U8P)),
        ("AV_SAMPLE_FMT_S16P", i64::from(ffi::AV_SAMPLE_FMT_S16P)),
        ("AV_SAMPLE_FMT_S32P", i64::from(ffi::AV_SAMPLE_FMT_S32P)),
        ("AV_SAMPLE_FMT_FLTP", i64::from(ffi::AV_SAMPLE_FMT_FLTP)),
        ("AV_SAMPLE_FMT_DBLP", i64::from(ffi::AV_SAMPLE_FMT_DBLP)),
        ("AV_CODEC_ID_MJPEG", i64::from(ffi::AV_CODEC_ID_MJPEG)),
        ("AV_CODEC_ID_H264", i64::from(ffi::AV_CODEC_ID_H264)),
        ("AV_CODEC_ID_FFV1", i64::from(ffi::AV_CODEC_ID_FFV1)),
        ("AV_CODEC_ID_VP8", i64::from(ffi::AV_CODEC_ID_VP8)),
        ("AV_CODEC_ID_VP9", i64::from(ffi::AV_CODEC_ID_VP9)),
        ("AV_CODEC_ID_HEVC", i64::from(ffi::AV_CODEC_ID_HEVC)),
        ("AV_CODEC_ID_AV1", i64::from(ffi::AV_CODEC_ID_AV1)),
        (
            "AV_CODEC_ID_PCM_S16LE",
            i64::from(ffi::AV_CODEC_ID_PCM_S16LE),
        ),
        (
            "AV_CODEC_ID_PCM_F32LE",
            i64::from(ffi::AV_CODEC_ID_PCM_F32LE),
        ),
        ("AV_CODEC_ID_AAC", i64::from(ffi::AV_CODEC_ID_AAC)),
        ("AV_CODEC_ID_VORBIS", i64::from(ffi::AV_CODEC_ID_VORBIS)),
        ("AV_CODEC_ID_FLAC", i64::from(ffi::AV_CODEC_ID_FLAC)),
        ("AV_CODEC_ID_OPUS", i64::from(ffi::AV_CODEC_ID_OPUS)),
        ("AVCOL_RANGE_MPEG", i64::from(ffi::AVCOL_RANGE_MPEG)),
        ("AVCOL_RANGE_JPEG", i64::from(ffi::AVCOL_RANGE_JPEG)),
        (
            "AVChannelLayout.nb_channels",
            ffi::AVCHLAYOUT_NB_CHANNELS_OFFSET as i64,
        ),
        ("AVFrame.data", ffi::AVFRAME_DATA_OFFSET as i64),
        ("AVFrame.linesize", ffi::AVFRAME_LINESIZE_OFFSET as i64),
        (
            "AVFrame.extended_data",
            ffi::AVFRAME_EXTENDED_DATA_OFFSET as i64,
        ),
        ("AVFrame.width", ffi::AVFRAME_WIDTH_OFFSET as i64),
        ("AVFrame.height", ffi::AVFRAME_HEIGHT_OFFSET as i64),
        ("AVFrame.nb_samples", ffi::AVFRAME_NB_SAMPLES_OFFSET as i64),
        ("AVFrame.format", ffi::AVFRAME_FORMAT_OFFSET as i64),
        ("AVFrame.pts", ffi::AVFRAME_PTS_OFFSET as i64),
        (
            "AVFrame.sample_rate",
            ffi::AVFRAME_SAMPLE_RATE_OFFSET as i64,
        ),
        (
            "AVFrame.color_range",
            ffi::AVFRAME_COLOR_RANGE_OFFSET as i64,
        ),
        (
            "AVFrame.color_primaries",
            ffi::AVFRAME_COLOR_PRIMARIES_OFFSET as i64,
        ),
        ("AVFrame.color_trc", ffi::AVFRAME_COLOR_TRC_OFFSET as i64),
        ("AVFrame.colorspace", ffi::AVFRAME_COLORSPACE_OFFSET as i64),
        ("AVFrame.ch_layout", ffi::AVFRAME_CH_LAYOUT_OFFSET as i64),
        ("AVPacket.pts", ffi::AVPACKET_PTS_OFFSET as i64),
        ("AVPacket.dts", ffi::AVPACKET_DTS_OFFSET as i64),
        ("AVPacket.data", ffi::AVPACKET_DATA_OFFSET as i64),
        ("AVPacket.size", ffi::AVPACKET_SIZE_OFFSET as i64),
        (
            "AVPacket.stream_index",
            ffi::AVPACKET_STREAM_INDEX_OFFSET as i64,
        ),
        ("AVPacket.flags", ffi::AVPACKET_FLAGS_OFFSET as i64),
        ("AVPacket.duration", ffi::AVPACKET_DURATION_OFFSET as i64),
        (
            "AVCodecContext.bit_rate",
            ffi::AVCODECCTX_BIT_RATE_OFFSET as i64,
        ),
        ("AVCodecContext.flags", ffi::AVCODECCTX_FLAGS_OFFSET as i64),
        (
            "AVCodecContext.extradata",
            ffi::AVCODECCTX_EXTRADATA_OFFSET as i64,
        ),
        (
            "AVCodecContext.extradata_size",
            ffi::AVCODECCTX_EXTRADATA_SIZE_OFFSET as i64,
        ),
        (
            "AVCodecContext.time_base",
            ffi::AVCODECCTX_TIME_BASE_OFFSET as i64,
        ),
        (
            "AVCodecContext.framerate",
            ffi::AVCODECCTX_FRAMERATE_OFFSET as i64,
        ),
        ("AVCodecContext.width", ffi::AVCODECCTX_WIDTH_OFFSET as i64),
        (
            "AVCodecContext.height",
            ffi::AVCODECCTX_HEIGHT_OFFSET as i64,
        ),
        (
            "AVCodecContext.pix_fmt",
            ffi::AVCODECCTX_PIX_FMT_OFFSET as i64,
        ),
        (
            "AVCodecContext.gop_size",
            ffi::AVCODECCTX_GOP_SIZE_OFFSET as i64,
        ),
        (
            "AVCodecContext.sample_rate",
            ffi::AVCODECCTX_SAMPLE_RATE_OFFSET as i64,
        ),
        (
            "AVCodecContext.sample_fmt",
            ffi::AVCODECCTX_SAMPLE_FMT_OFFSET as i64,
        ),
        (
            "AVCodecContext.ch_layout",
            ffi::AVCODECCTX_CH_LAYOUT_OFFSET as i64,
        ),
        (
            "AVCodecContext.frame_size",
            ffi::AVCODECCTX_FRAME_SIZE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.codec_type",
            ffi::AVCODECPAR_CODEC_TYPE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.codec_id",
            ffi::AVCODECPAR_CODEC_ID_OFFSET as i64,
        ),
        (
            "AVCodecParameters.extradata",
            ffi::AVCODECPAR_EXTRADATA_OFFSET as i64,
        ),
        (
            "AVCodecParameters.extradata_size",
            ffi::AVCODECPAR_EXTRADATA_SIZE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.format",
            ffi::AVCODECPAR_FORMAT_OFFSET as i64,
        ),
        (
            "AVCodecParameters.bit_rate",
            ffi::AVCODECPAR_BIT_RATE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.width",
            ffi::AVCODECPAR_WIDTH_OFFSET as i64,
        ),
        (
            "AVCodecParameters.height",
            ffi::AVCODECPAR_HEIGHT_OFFSET as i64,
        ),
        (
            "AVCodecParameters.color_range",
            ffi::AVCODECPAR_COLOR_RANGE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.color_primaries",
            ffi::AVCODECPAR_COLOR_PRIMARIES_OFFSET as i64,
        ),
        (
            "AVCodecParameters.color_trc",
            ffi::AVCODECPAR_COLOR_TRC_OFFSET as i64,
        ),
        (
            "AVCodecParameters.color_space",
            ffi::AVCODECPAR_COLOR_SPACE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.ch_layout",
            ffi::AVCODECPAR_CH_LAYOUT_OFFSET as i64,
        ),
        (
            "AVCodecParameters.sample_rate",
            ffi::AVCODECPAR_SAMPLE_RATE_OFFSET as i64,
        ),
        (
            "AVCodecParameters.frame_size",
            ffi::AVCODECPAR_FRAME_SIZE_OFFSET as i64,
        ),
        ("AVBSFContext.par_in", ffi::AVBSFCTX_PAR_IN_OFFSET as i64),
        ("AVBSFContext.par_out", ffi::AVBSFCTX_PAR_OUT_OFFSET as i64),
        (
            "AVBSFContext.time_base_in",
            ffi::AVBSFCTX_TIME_BASE_IN_OFFSET as i64,
        ),
        (
            "AVBSFContext.time_base_out",
            ffi::AVBSFCTX_TIME_BASE_OUT_OFFSET as i64,
        ),
        ("AVInputFormat.name", ffi::AVINPUTFORMAT_NAME_OFFSET as i64),
        (
            "AVOutputFormat.flags",
            ffi::AVOUTPUTFORMAT_FLAGS_OFFSET as i64,
        ),
        ("AVStream.index", ffi::AVSTREAM_INDEX_OFFSET as i64),
        ("AVStream.codecpar", ffi::AVSTREAM_CODECPAR_OFFSET as i64),
        ("AVStream.time_base", ffi::AVSTREAM_TIME_BASE_OFFSET as i64),
        ("AVStream.duration", ffi::AVSTREAM_DURATION_OFFSET as i64),
        ("AVStream.nb_frames", ffi::AVSTREAM_NB_FRAMES_OFFSET as i64),
        (
            "AVStream.avg_frame_rate",
            ffi::AVSTREAM_AVG_FRAME_RATE_OFFSET as i64,
        ),
        (
            "AVFormatContext.iformat",
            ffi::AVFORMATCTX_IFORMAT_OFFSET as i64,
        ),
        (
            "AVFormatContext.oformat",
            ffi::AVFORMATCTX_OFORMAT_OFFSET as i64,
        ),
        ("AVFormatContext.pb", ffi::AVFORMATCTX_PB_OFFSET as i64),
        ("AVIOContext.buffer", ffi::AVIOCONTEXT_BUFFER_OFFSET as i64),
        (
            "AVFormatContext.nb_streams",
            ffi::AVFORMATCTX_NB_STREAMS_OFFSET as i64,
        ),
        (
            "AVFormatContext.streams",
            ffi::AVFORMATCTX_STREAMS_OFFSET as i64,
        ),
        (
            "AVFormatContext.duration",
            ffi::AVFORMATCTX_DURATION_OFFSET as i64,
        ),
    ]
}

const C_OFFSETOF_PROBE_SOURCE: &str = r#"
#include <errno.h>
#include <stddef.h>
#include <stdio.h>
#include <libavutil/frame.h>
#include <libavutil/channel_layout.h>
#include <libavcodec/packet.h>
#include <libavcodec/avcodec.h>
#include <libavcodec/codec_id.h>
#include <libavcodec/codec_par.h>
#include <libavcodec/bsf.h>
#include <libavformat/avformat.h>
#include <libswscale/swscale.h>

#define EMIT_OFF(s, f) printf("%s.%s=%zu\n", #s, #f, offsetof(s, f))
#define EMIT_INT(name, val) printf("%s=%lld\n", name, (long long)(val))

int main(void) {
    EMIT_INT("sizeof(AVRational)", sizeof(AVRational));
    EMIT_INT("sizeof(AVChannelLayout)", sizeof(AVChannelLayout));
    EMIT_INT("AV_PIX_FMT_YUV420P", AV_PIX_FMT_YUV420P);
    EMIT_INT("AV_PIX_FMT_YUVJ420P", AV_PIX_FMT_YUVJ420P);
    EMIT_INT("SWS_BILINEAR", SWS_BILINEAR);
    EMIT_INT("AVMEDIA_TYPE_VIDEO", AVMEDIA_TYPE_VIDEO);
    EMIT_INT("AVMEDIA_TYPE_AUDIO", AVMEDIA_TYPE_AUDIO);
    EMIT_INT("AVIO_FLAG_WRITE", AVIO_FLAG_WRITE);
    EMIT_INT("AVFMT_NOFILE", AVFMT_NOFILE);
    EMIT_INT("AVFMT_GLOBALHEADER", AVFMT_GLOBALHEADER);
    EMIT_INT("AV_CODEC_FLAG_GLOBAL_HEADER", AV_CODEC_FLAG_GLOBAL_HEADER);
    EMIT_INT("AV_CODEC_CONFIG_SAMPLE_FORMAT", AV_CODEC_CONFIG_SAMPLE_FORMAT);
    EMIT_INT("AV_PKT_FLAG_KEY", AV_PKT_FLAG_KEY);
    EMIT_INT("AV_INPUT_BUFFER_PADDING_SIZE", AV_INPUT_BUFFER_PADDING_SIZE);
    EMIT_INT("AV_NOPTS_VALUE", AV_NOPTS_VALUE);
    EMIT_INT("AVSEEK_FLAG_BACKWARD", AVSEEK_FLAG_BACKWARD);
    EMIT_INT("AV_TIME_BASE", AV_TIME_BASE);
    EMIT_INT("AVERROR_EOF", AVERROR_EOF);
    EMIT_INT("AVERROR_EAGAIN", AVERROR(EAGAIN));
    EMIT_INT("AV_SAMPLE_FMT_U8", AV_SAMPLE_FMT_U8);
    EMIT_INT("AV_SAMPLE_FMT_S16", AV_SAMPLE_FMT_S16);
    EMIT_INT("AV_SAMPLE_FMT_S32", AV_SAMPLE_FMT_S32);
    EMIT_INT("AV_SAMPLE_FMT_FLT", AV_SAMPLE_FMT_FLT);
    EMIT_INT("AV_SAMPLE_FMT_DBL", AV_SAMPLE_FMT_DBL);
    EMIT_INT("AV_SAMPLE_FMT_U8P", AV_SAMPLE_FMT_U8P);
    EMIT_INT("AV_SAMPLE_FMT_S16P", AV_SAMPLE_FMT_S16P);
    EMIT_INT("AV_SAMPLE_FMT_S32P", AV_SAMPLE_FMT_S32P);
    EMIT_INT("AV_SAMPLE_FMT_FLTP", AV_SAMPLE_FMT_FLTP);
    EMIT_INT("AV_SAMPLE_FMT_DBLP", AV_SAMPLE_FMT_DBLP);
    EMIT_INT("AV_CODEC_ID_MJPEG", AV_CODEC_ID_MJPEG);
    EMIT_INT("AV_CODEC_ID_H264", AV_CODEC_ID_H264);
    EMIT_INT("AV_CODEC_ID_FFV1", AV_CODEC_ID_FFV1);
    EMIT_INT("AV_CODEC_ID_VP8", AV_CODEC_ID_VP8);
    EMIT_INT("AV_CODEC_ID_VP9", AV_CODEC_ID_VP9);
    EMIT_INT("AV_CODEC_ID_HEVC", AV_CODEC_ID_HEVC);
    EMIT_INT("AV_CODEC_ID_AV1", AV_CODEC_ID_AV1);
    EMIT_INT("AV_CODEC_ID_PCM_S16LE", AV_CODEC_ID_PCM_S16LE);
    EMIT_INT("AV_CODEC_ID_PCM_F32LE", AV_CODEC_ID_PCM_F32LE);
    EMIT_INT("AV_CODEC_ID_AAC", AV_CODEC_ID_AAC);
    EMIT_INT("AV_CODEC_ID_VORBIS", AV_CODEC_ID_VORBIS);
    EMIT_INT("AV_CODEC_ID_FLAC", AV_CODEC_ID_FLAC);
    EMIT_INT("AV_CODEC_ID_OPUS", AV_CODEC_ID_OPUS);
    EMIT_INT("AVCOL_RANGE_MPEG", AVCOL_RANGE_MPEG);
    EMIT_INT("AVCOL_RANGE_JPEG", AVCOL_RANGE_JPEG);

    EMIT_OFF(AVChannelLayout, nb_channels);

    EMIT_OFF(AVFrame, data);
    EMIT_OFF(AVFrame, linesize);
    EMIT_OFF(AVFrame, extended_data);
    EMIT_OFF(AVFrame, width);
    EMIT_OFF(AVFrame, height);
    EMIT_OFF(AVFrame, nb_samples);
    EMIT_OFF(AVFrame, format);
    EMIT_OFF(AVFrame, pts);
    EMIT_OFF(AVFrame, sample_rate);
    EMIT_OFF(AVFrame, color_range);
    EMIT_OFF(AVFrame, color_primaries);
    EMIT_OFF(AVFrame, color_trc);
    EMIT_OFF(AVFrame, colorspace);
    EMIT_OFF(AVFrame, ch_layout);

    EMIT_OFF(AVPacket, pts);
    EMIT_OFF(AVPacket, dts);
    EMIT_OFF(AVPacket, data);
    EMIT_OFF(AVPacket, size);
    EMIT_OFF(AVPacket, stream_index);
    EMIT_OFF(AVPacket, flags);
    EMIT_OFF(AVPacket, duration);

    EMIT_OFF(AVCodecContext, bit_rate);
    EMIT_OFF(AVCodecContext, flags);
    EMIT_OFF(AVCodecContext, extradata);
    EMIT_OFF(AVCodecContext, extradata_size);
    EMIT_OFF(AVCodecContext, time_base);
    EMIT_OFF(AVCodecContext, framerate);
    EMIT_OFF(AVCodecContext, width);
    EMIT_OFF(AVCodecContext, height);
    EMIT_OFF(AVCodecContext, pix_fmt);
    EMIT_OFF(AVCodecContext, gop_size);
    EMIT_OFF(AVCodecContext, sample_rate);
    EMIT_OFF(AVCodecContext, sample_fmt);
    EMIT_OFF(AVCodecContext, ch_layout);
    EMIT_OFF(AVCodecContext, frame_size);

    EMIT_OFF(AVCodecParameters, codec_type);
    EMIT_OFF(AVCodecParameters, codec_id);
    EMIT_OFF(AVCodecParameters, extradata);
    EMIT_OFF(AVCodecParameters, extradata_size);
    EMIT_OFF(AVCodecParameters, format);
    EMIT_OFF(AVCodecParameters, bit_rate);
    EMIT_OFF(AVCodecParameters, width);
    EMIT_OFF(AVCodecParameters, height);
    EMIT_OFF(AVCodecParameters, color_range);
    EMIT_OFF(AVCodecParameters, color_primaries);
    EMIT_OFF(AVCodecParameters, color_trc);
    EMIT_OFF(AVCodecParameters, color_space);
    EMIT_OFF(AVCodecParameters, ch_layout);
    EMIT_OFF(AVCodecParameters, sample_rate);
    EMIT_OFF(AVCodecParameters, frame_size);

    EMIT_OFF(AVBSFContext, par_in);
    EMIT_OFF(AVBSFContext, par_out);
    EMIT_OFF(AVBSFContext, time_base_in);
    EMIT_OFF(AVBSFContext, time_base_out);

    EMIT_OFF(AVInputFormat, name);
    EMIT_OFF(AVOutputFormat, flags);

    EMIT_OFF(AVStream, index);
    EMIT_OFF(AVStream, codecpar);
    EMIT_OFF(AVStream, time_base);
    EMIT_OFF(AVStream, duration);
    EMIT_OFF(AVStream, nb_frames);
    EMIT_OFF(AVStream, avg_frame_rate);

    EMIT_OFF(AVFormatContext, iformat);
    EMIT_OFF(AVFormatContext, oformat);
    EMIT_OFF(AVFormatContext, pb);
    EMIT_OFF(AVIOContext, buffer);
    EMIT_OFF(AVFormatContext, nb_streams);
    EMIT_OFF(AVFormatContext, streams);
    EMIT_OFF(AVFormatContext, duration);
    return 0;
}
"#;

fn probe_parent_dir() -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let cache_root = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|h| h.join(".cache"))
            });
        if let Some(cache) = cache_root
            && cache.is_dir()
        {
            let private_parent = cache.join("broadsword-ffmpeg-probe");
            let ok = match std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&private_parent)
            {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::fs::symlink_metadata(&private_parent)
                        .map(|m| m.file_type().is_dir() && (m.permissions().mode() & 0o077) == 0)
                        .unwrap_or(false)
                }
                Err(_) => false,
            };
            if ok {
                return private_parent;
            }
        }
    }
    std::env::temp_dir()
}

fn random_probe_token() -> u128 {
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let mut buf = [0_u8; 16];
            if f.read_exact(&mut buf).is_ok() {
                return u128::from_ne_bytes(buf);
            }
        }
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u32(std::process::id());
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    (u128::from(h1.finish()) << 64) | u128::from(h2.finish())
}

struct TempProbeDir(PathBuf);

impl TempProbeDir {
    fn create(include_dir: &Path) -> Result<Self, FfmpegError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let token = random_probe_token();
        let dir = probe_parent_dir().join(format!(
            "broadsword_ffmpeg_offsetof_{}_{seq}_{token:032x}",
            std::process::id()
        ));
        Self::create_at(dir, include_dir)
    }

    fn create_at(dir: PathBuf, include_dir: &Path) -> Result<Self, FfmpegError> {
        // Non-recursive creation invokes `mkdir` directly so pre-existing paths fail atomically.
        #[cfg(unix)]
        let res = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let res = std::fs::create_dir(&dir);

        res.map_err(|e| FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!(
                "failed to create temporary probe directory {}: {e}",
                dir.display()
            ),
        })?;
        Ok(Self(dir))
    }
}

impl Drop for TempProbeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn find_c_compiler() -> Option<&'static str> {
    for cc in ["cc", "gcc", "clang"] {
        let ok = std::process::Command::new(cc)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(cc);
        }
    }
    None
}

/// Verifies all hardcoded FFmpeg C-ABI struct field offsets and constants against
/// FFmpeg headers under `root_dir` (`<root_dir>/include`, or `<root_dir>/../include`
/// when `root_dir` is a direct `lib` or `bin` directory) using a compiled C `offsetof()` probe.
///
/// Intended for test-time and SDK build verification (not called during runtime library loading).
/// Fails clearly with [`FfmpegError::StructLayoutCheckFailed`] whenever headers are absent,
/// the C compiler cannot compile the probe, or any struct offset differs from Rust constants.
pub fn verify_struct_layout_against_headers(root_dir: &Path) -> Result<(), FfmpegError> {
    let direct_include = root_dir.join("include");
    if direct_include.is_dir() {
        return verify_struct_layout_in_include_dir(&direct_include);
    }
    if matches!(
        root_dir.file_name().and_then(|n| n.to_str()),
        Some("lib" | "bin")
    ) && let Some(parent) = root_dir.parent()
    {
        let sibling_include = parent.join("include");
        if sibling_include.is_dir() {
            return verify_struct_layout_in_include_dir(&sibling_include);
        }
    }
    verify_struct_layout_in_include_dir(&direct_include)
}

/// Verifies all hardcoded FFmpeg C-ABI struct field offsets and constants directly against
/// `include_dir` (the directory containing `libavutil/`, `libavcodec/`, `libavformat/`).
pub fn verify_struct_layout_in_include_dir(include_dir: &Path) -> Result<(), FfmpegError> {
    if !include_dir.is_dir() {
        return Err(FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason:
                "FFmpeg headers directory `include/` is absent; cannot verify C-ABI struct layout"
                    .to_string(),
        });
    }
    for rel in REQUIRED_FFMPEG_HEADERS {
        let hdr = include_dir.join(rel);
        if !hdr.is_file() {
            return Err(FfmpegError::StructLayoutCheckFailed {
                include_dir: include_dir.to_path_buf(),
                reason: format!(
                    "required FFmpeg header `{rel}` is absent at {}",
                    hdr.display()
                ),
            });
        }
    }

    let cc = find_c_compiler().ok_or_else(|| FfmpegError::StructLayoutCheckFailed {
        include_dir: include_dir.to_path_buf(),
        reason: "no C compiler (`cc`, `gcc`, or `clang`) available on PATH to verify FFmpeg struct layout".to_string(),
    })?;

    let tmp = TempProbeDir::create(include_dir)?;
    let src_path = tmp.0.join("ffmpeg_offsetof_probe.c");
    let bin_path = tmp.0.join(if cfg!(windows) {
        "ffmpeg_offsetof_probe.exe"
    } else {
        "ffmpeg_offsetof_probe"
    });

    std::fs::write(&src_path, C_OFFSETOF_PROBE_SOURCE).map_err(|e| {
        FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!("failed to write C offsetof probe source: {e}"),
        }
    })?;

    let compile = std::process::Command::new(cc)
        .arg("-I")
        .arg(include_dir)
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .map_err(|e| FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!("failed to invoke C compiler `{cc}`: {e}"),
        })?;

    if !compile.status.success() {
        let stderr = String::from_utf8_lossy(&compile.stderr);
        return Err(FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!(
                "C compiler `{cc}` failed compiling offsetof probe (exit {:?}): {}",
                compile.status.code(),
                stderr.trim()
            ),
        });
    }

    let run = std::process::Command::new(&bin_path)
        .output()
        .map_err(|e| FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!("failed to execute compiled offsetof probe: {e}"),
        })?;

    if !run.status.success() {
        let stderr = String::from_utf8_lossy(&run.stderr);
        return Err(FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!(
                "offsetof probe exited with {:?}: {}",
                run.status.code(),
                stderr.trim()
            ),
        });
    }

    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut observed = std::collections::HashMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(FfmpegError::StructLayoutCheckFailed {
                include_dir: include_dir.to_path_buf(),
                reason: format!("malformed offsetof probe output line: `{trimmed}`"),
            });
        };
        let parsed = v
            .parse::<i64>()
            .map_err(|e| FfmpegError::StructLayoutCheckFailed {
                include_dir: include_dir.to_path_buf(),
                reason: format!("invalid integer value `{v}` for `{k}`: {e}"),
            })?;
        observed.insert(k.to_string(), parsed);
    }

    let mut mismatches = Vec::new();
    for (key, expected) in expected_struct_layout_entries() {
        match observed.get(key) {
            Some(&actual) if actual == expected => {}
            Some(&actual) => {
                mismatches.push(format!("{key}: Rust={expected}, C_header={actual}"));
            }
            None => {
                mismatches.push(format!("{key}: missing from C probe output"));
            }
        }
    }

    if !mismatches.is_empty() {
        return Err(FfmpegError::StructLayoutCheckFailed {
            include_dir: include_dir.to_path_buf(),
            reason: format!("FFmpeg C-ABI layout mismatch: {}", mismatches.join("; ")),
        });
    }

    Ok(())
}

fn resolve_ffmpeg_root_dir() -> Result<PathBuf, FfmpegError> {
    Ok(foundation::native::resolve_from_manifest_or_cwd(
        NativeLib::Ffmpeg,
        option_env!("CARGO_MANIFEST_DIR"),
    )?)
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: FFmpeg version/configuration/license getters return static NUL-terminated ASCII/UTF-8 strings.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn is_gpl_forbidden(configuration: &str, license: &str) -> bool {
    if configuration.contains("--enable-gpl") || configuration.contains("--enable-nonfree") {
        return true;
    }
    let lic_upper = license.to_ascii_uppercase();
    // Note: "LGPL" contains "GPL" as a substring, so reject GPL only when not LGPL.
    lic_upper.contains("GPL") && !lic_upper.contains("LGPL")
}

fn validate_library_policy(
    avutil_ver: FfmpegVersion,
    avcodec_ver: FfmpegVersion,
    avformat_ver: FfmpegVersion,
    swscale_ver: FfmpegVersion,
    swresample_ver: FfmpegVersion,
    configs: [&str; 3],
    license: &str,
) -> Result<(), FfmpegError> {
    let checks = [
        ("avutil", avutil_ver, EXPECTED_AVUTIL_MAJOR),
        ("avcodec", avcodec_ver, EXPECTED_AVCODEC_MAJOR),
        ("avformat", avformat_ver, EXPECTED_AVFORMAT_MAJOR),
        ("swscale", swscale_ver, EXPECTED_SWSCALE_MAJOR),
        ("swresample", swresample_ver, EXPECTED_SWRESAMPLE_MAJOR),
    ];
    for (name, actual, expected_major) in checks {
        if actual.major != expected_major {
            return Err(FfmpegError::UnsupportedVersion {
                library: name,
                actual,
                expected_major,
            });
        }
    }
    for cfg in configs {
        if is_gpl_forbidden(cfg, license) {
            return Err(FfmpegError::GplBuildRejected {
                configuration: cfg.to_string(),
                license: license.to_string(),
            });
        }
    }
    Ok(())
}

impl FfmpegNative {
    /// Returns the process-wide cached FFmpeg loader resolved via `foundation::native::NativeLocator`.
    pub fn global() -> Result<&'static Self, FfmpegError> {
        if let Some(inst) = GLOBAL_FFMPEG.get() {
            return Ok(inst);
        }
        let loaded = Self::load()?;
        let _ = GLOBAL_FFMPEG.set(loaded);
        GLOBAL_FFMPEG
            .get()
            .ok_or_else(|| FfmpegError::Locator("failed to initialize global FFmpeg handle".into()))
    }

    /// Resolves `NativeLib::Ffmpeg` via `NativeLocator` and loads the staged LGPL shared libraries.
    pub fn load() -> Result<Self, FfmpegError> {
        let root_dir = resolve_ffmpeg_root_dir()?;
        Self::load_from_dir(&root_dir)
    }

    /// Resolves `NativeLib::Ffmpeg` from an explicit `NativeLocator` and loads its shared libraries.
    pub fn load_from_locator(locator: &NativeLocator) -> Result<Self, FfmpegError> {
        let root_dir = locator.resolve(NativeLib::Ffmpeg)?;
        Self::load_from_dir(&root_dir)
    }

    /// Loads FFmpeg shared libraries from `<root_dir>/lib/` or `<root_dir>/bin/` (or `<root_dir>` directly)
    /// in topological dependency order.
    pub fn load_from_dir(root_dir: &Path) -> Result<Self, FfmpegError> {
        let (bin_dir, paths) = resolve_lib_dir(root_dir)?;

        // Load in topological dependency order: avutil -> swresample -> swscale -> avcodec -> avformat.
        let avutil = dynload::SharedLibrary::open(LIB_FILENAMES[0], &paths[0])?;
        let swresample = dynload::SharedLibrary::open(LIB_FILENAMES[1], &paths[1])?;
        let swscale = dynload::SharedLibrary::open(LIB_FILENAMES[2], &paths[2])?;
        let avcodec = dynload::SharedLibrary::open(LIB_FILENAMES[3], &paths[3])?;
        let avformat = dynload::SharedLibrary::open(LIB_FILENAMES[4], &paths[4])?;

        // SAFETY: Every symbol name and `extern "C" fn` signature below matches
        // `shared/native/ffmpeg-lgpl-9.1/include/libav*/*.h` verbatim.
        let api = unsafe {
            FfmpegApi {
                avutil_version: avutil.symbol("avutil_version")?,
                avutil_configuration: avutil.symbol("avutil_configuration")?,
                avutil_license: avutil.symbol("avutil_license")?,
                av_version_info: avutil.symbol("av_version_info")?,
                av_strerror: avutil.symbol("av_strerror")?,
                av_opt_set: avutil.symbol("av_opt_set")?,
                av_mallocz: avutil.symbol("av_mallocz")?,
                av_free: avutil.symbol("av_free")?,
                av_channel_layout_default: avutil.symbol("av_channel_layout_default")?,
                av_channel_layout_copy: avutil.symbol("av_channel_layout_copy")?,
                av_channel_layout_uninit: avutil.symbol("av_channel_layout_uninit")?,
                av_frame_alloc: avutil.symbol("av_frame_alloc")?,
                av_frame_get_buffer: avutil.symbol("av_frame_get_buffer")?,
                av_frame_make_writable: avutil.symbol("av_frame_make_writable")?,
                av_frame_unref: avutil.symbol("av_frame_unref")?,
                av_frame_free: avutil.symbol("av_frame_free")?,

                swresample_version: swresample.symbol("swresample_version")?,
                swr_alloc_set_opts2: swresample.symbol("swr_alloc_set_opts2")?,
                swr_init: swresample.symbol("swr_init")?,
                swr_convert: swresample.symbol("swr_convert")?,
                swr_get_out_samples: swresample.symbol("swr_get_out_samples")?,
                swr_free: swresample.symbol("swr_free")?,
                swscale_version: swscale.symbol("swscale_version")?,
                sws_get_context: swscale.symbol("sws_getContext")?,
                sws_scale: swscale.symbol("sws_scale")?,
                sws_free_context: swscale.symbol("sws_freeContext")?,

                avcodec_version: avcodec.symbol("avcodec_version")?,
                avcodec_configuration: avcodec.symbol("avcodec_configuration")?,
                avcodec_find_encoder_by_name: avcodec.symbol("avcodec_find_encoder_by_name")?,
                avcodec_find_decoder: avcodec.symbol("avcodec_find_decoder")?,
                avcodec_find_decoder_by_name: avcodec.symbol("avcodec_find_decoder_by_name")?,
                avcodec_get_supported_config: avcodec.symbol("avcodec_get_supported_config")?,
                avcodec_alloc_context3: avcodec.symbol("avcodec_alloc_context3")?,
                avcodec_open2: avcodec.symbol("avcodec_open2")?,
                avcodec_free_context: avcodec.symbol("avcodec_free_context")?,
                avcodec_parameters_from_context: avcodec
                    .symbol("avcodec_parameters_from_context")?,
                avcodec_parameters_to_context: avcodec.symbol("avcodec_parameters_to_context")?,
                avcodec_parameters_copy: avcodec.symbol("avcodec_parameters_copy")?,
                avcodec_send_frame: avcodec.symbol("avcodec_send_frame")?,
                avcodec_receive_packet: avcodec.symbol("avcodec_receive_packet")?,
                avcodec_send_packet: avcodec.symbol("avcodec_send_packet")?,
                avcodec_receive_frame: avcodec.symbol("avcodec_receive_frame")?,
                av_packet_alloc: avcodec.symbol("av_packet_alloc")?,
                av_new_packet: avcodec.symbol("av_new_packet")?,
                av_packet_unref: avcodec.symbol("av_packet_unref")?,
                av_packet_free: avcodec.symbol("av_packet_free")?,
                av_packet_rescale_ts: avcodec.symbol("av_packet_rescale_ts")?,
                av_bsf_get_by_name: avcodec.symbol("av_bsf_get_by_name")?,
                av_bsf_alloc: avcodec.symbol("av_bsf_alloc")?,
                av_bsf_init: avcodec.symbol("av_bsf_init")?,
                av_bsf_send_packet: avcodec.symbol("av_bsf_send_packet")?,
                av_bsf_receive_packet: avcodec.symbol("av_bsf_receive_packet")?,
                av_bsf_free: avcodec.symbol("av_bsf_free")?,
                av_bsf_flush: avcodec.symbol("av_bsf_flush")?,

                avformat_version: avformat.symbol("avformat_version")?,
                avformat_configuration: avformat.symbol("avformat_configuration")?,
                avformat_alloc_context: avformat.symbol("avformat_alloc_context")?,
                avio_alloc_context: avformat.symbol("avio_alloc_context")?,
                avio_context_free: avformat.symbol("avio_context_free")?,
                avformat_alloc_output_context2: avformat
                    .symbol("avformat_alloc_output_context2")?,
                avformat_new_stream: avformat.symbol("avformat_new_stream")?,
                avio_open: avformat.symbol("avio_open")?,
                avio_closep: avformat.symbol("avio_closep")?,
                avformat_write_header: avformat.symbol("avformat_write_header")?,
                av_interleaved_write_frame: avformat.symbol("av_interleaved_write_frame")?,
                av_write_trailer: avformat.symbol("av_write_trailer")?,
                avformat_open_input: avformat.symbol("avformat_open_input")?,
                avformat_find_stream_info: avformat.symbol("avformat_find_stream_info")?,
                av_find_best_stream: avformat.symbol("av_find_best_stream")?,
                av_read_frame: avformat.symbol("av_read_frame")?,
                av_seek_frame: avformat.symbol("av_seek_frame")?,
                avformat_close_input: avformat.symbol("avformat_close_input")?,
                avformat_free_context: avformat.symbol("avformat_free_context")?,
            }
        };

        // SAFETY: All version/configuration/license functions take zero arguments and return constants/static strings.
        let (
            avutil_ver,
            avcodec_ver,
            avformat_ver,
            swscale_ver,
            swresample_ver,
            avutil_cfg,
            avcodec_cfg,
            avformat_cfg,
            license,
        ) = unsafe {
            (
                FfmpegVersion::from_av_version_int((api.avutil_version)()),
                FfmpegVersion::from_av_version_int((api.avcodec_version)()),
                FfmpegVersion::from_av_version_int((api.avformat_version)()),
                FfmpegVersion::from_av_version_int((api.swscale_version)()),
                FfmpegVersion::from_av_version_int((api.swresample_version)()),
                cstr_to_string((api.avutil_configuration)()),
                cstr_to_string((api.avcodec_configuration)()),
                cstr_to_string((api.avformat_configuration)()),
                cstr_to_string((api.avutil_license)()),
            )
        };

        validate_library_policy(
            avutil_ver,
            avcodec_ver,
            avformat_ver,
            swscale_ver,
            swresample_ver,
            [&avutil_cfg, &avcodec_cfg, &avformat_cfg],
            &license,
        )?;

        let info = FfmpegLibraryInfo {
            root_dir: root_dir.to_path_buf(),
            bin_dir,
            versions: FfmpegLibraryVersions {
                avutil: avutil_ver,
                avcodec: avcodec_ver,
                avformat: avformat_ver,
                swscale: swscale_ver,
                swresample: swresample_ver,
            },
            configuration: avutil_cfg,
            license,
        };

        Ok(Self {
            _avformat: avformat,
            _avcodec: avcodec,
            _swscale: swscale,
            _swresample: swresample,
            _avutil: avutil,
            api,
            info,
        })
    }

    #[must_use]
    pub fn info(&self) -> &FfmpegLibraryInfo {
        &self.info
    }

    /// FFmpeg release version string reported by `av_version_info()` (e.g. `"9.1"`).
    #[must_use]
    pub fn release_version(&self) -> String {
        // SAFETY: `av_version_info` takes no arguments and returns a static NUL-terminated string.
        cstr_to_string(unsafe { (self.api.av_version_info)() })
    }

    #[inline]
    pub(crate) fn api(&self) -> &FfmpegApi {
        &self.api
    }

    /// Queries whether an LGPL-allowed encoder exists in the loaded `avcodec` library.
    pub fn has_encoder(&self, name: &str) -> Result<bool, FfmpegError> {
        if GPL_FORBIDDEN_ENCODERS
            .iter()
            .any(|&g| g.eq_ignore_ascii_case(name))
        {
            return Ok(false);
        }
        let c_name = CString::new(name)
            .map_err(|_| FfmpegError::InvalidInput("encoder name contains interior NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; `avcodec_find_encoder_by_name` returns static pointer or null.
        let enc = unsafe { (self.api.avcodec_find_encoder_by_name)(c_name.as_ptr()) };
        Ok(!enc.is_null())
    }

    /// Queries whether a named decoder exists in the loaded `avcodec` library.
    pub fn has_decoder(&self, name: &str) -> Result<bool, FfmpegError> {
        let c_name = CString::new(name)
            .map_err(|_| FfmpegError::InvalidInput("decoder name contains interior NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; `avcodec_find_decoder_by_name` returns static pointer or null.
        let dec = unsafe { (self.api.avcodec_find_decoder_by_name)(c_name.as_ptr()) };
        Ok(!dec.is_null())
    }

    /// Queries whether a named bitstream filter exists in the loaded `avcodec` library.
    pub fn has_bsf(&self, name: &str) -> Result<bool, FfmpegError> {
        let c_name = CString::new(name)
            .map_err(|_| FfmpegError::InvalidInput("bsf name contains interior NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; `av_bsf_get_by_name` returns static pointer or null.
        let bsf = unsafe { (self.api.av_bsf_get_by_name)(c_name.as_ptr()) };
        Ok(!bsf.is_null())
    }

    pub(crate) fn strerror(&self, code: c_int) -> String {
        let mut buf = [0_u8; 128];
        // SAFETY: `buf` is 128 writable bytes and `av_strerror` always NUL-terminates when size > 0.
        let rc =
            unsafe { (self.api.av_strerror)(code, buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
        if rc < 0 {
            return format!("AVERROR({code})");
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    pub(crate) fn check_rc(&self, op: &'static str, rc: c_int) -> Result<(), FfmpegError> {
        if rc < 0 {
            return Err(FfmpegError::FfmpegCall {
                op,
                code: rc,
                detail: self.strerror(rc),
            });
        }
        Ok(())
    }

    /// Encodes planar YUV 4:2:0 `VideoFrame`s and muxes them into `out_path` in-process using LGPL FFmpeg.
    pub fn encode_mux_yuv420_to_file(
        &self,
        frames: &[VideoFrame],
        out_path: &Path,
        config: &EncodeConfig,
    ) -> Result<(), FfmpegError> {
        if frames.is_empty() {
            return Err(FfmpegError::InvalidInput(
                "frames slice must not be empty".into(),
            ));
        }
        if config.fps == 0 {
            return Err(FfmpegError::InvalidInput("fps must be > 0".into()));
        }
        if GPL_FORBIDDEN_ENCODERS
            .iter()
            .any(|&g| g.eq_ignore_ascii_case(&config.codec_name))
        {
            return Err(FfmpegError::GplBuildRejected {
                configuration: format!("requested GPL encoder `{}`", config.codec_name),
                license: self.info.license.clone(),
            });
        }

        let width = frames[0].width;
        let height = frames[0].height;
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(FfmpegError::InvalidInput(format!(
                "YUV420p encode requires non-zero even dimensions, got {width}x{height}"
            )));
        }
        let width_i32 = i32::try_from(width)
            .map_err(|_| FfmpegError::InvalidInput("width exceeds i32::MAX".into()))?;
        let height_i32 = i32::try_from(height)
            .map_err(|_| FfmpegError::InvalidInput("height exceeds i32::MAX".into()))?;
        let fps_i32 = i32::try_from(config.fps)
            .map_err(|_| FfmpegError::InvalidInput("fps exceeds i32::MAX".into()))?;
        let gop_i32 = i32::try_from(config.gop_size)
            .map_err(|_| FfmpegError::InvalidInput("gop_size exceeds i32::MAX".into()))?;

        for (idx, fr) in frames.iter().enumerate() {
            if fr.width != width || fr.height != height || !fr.is_valid_layout() {
                return Err(FfmpegError::InvalidInput(format!(
                    "frame {idx} dimension/layout mismatch (expected {width}x{height})"
                )));
            }
        }

        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| FfmpegError::InvalidInput(format!("create_dir_all failed: {e}")))?;
        }

        let c_out_path = path_to_cstring(out_path)?;
        let c_codec = CString::new(config.codec_name.as_str())
            .map_err(|_| FfmpegError::InvalidInput("codec_name contains NUL".into()))?;
        let c_fmt =
            match &config.container_format {
                Some(fmt_name) => Some(CString::new(fmt_name.as_str()).map_err(|_| {
                    FfmpegError::InvalidInput("container_format contains NUL".into())
                })?),
                None => None,
            };

        // SAFETY: Output context allocated by FFmpeg and freed by `OutputCtxGuard` on drop.
        let mut out_guard = OutputCtxGuard::new(&self.api, c_fmt.as_deref(), &c_out_path)?;

        // SAFETY: `c_codec` is NUL-terminated; encoder pointer is static inside libavcodec.
        let encoder = unsafe { (self.api.avcodec_find_encoder_by_name)(c_codec.as_ptr()) };
        if encoder.is_null() {
            return Err(FfmpegError::InvalidInput(format!(
                "LGPL encoder `{}` not found in loaded avcodec",
                config.codec_name
            )));
        }

        let enc_guard = CodecCtxGuard::alloc(&self.api, encoder)?;
        let enc_time_base = ffi::AVRational {
            num: 1,
            den: fps_i32,
        };
        let enc_framerate = ffi::AVRational {
            num: fps_i32,
            den: 1,
        };

        // SAFETY: `enc_guard.ptr` is an allocated AVCodecContext; all offsets verified against headers.
        unsafe {
            let base = enc_guard.ptr.cast::<u8>();
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_WIDTH_OFFSET, width_i32);
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_HEIGHT_OFFSET, height_i32);
            ffi::write_at::<c_int>(
                base,
                ffi::AVCODECCTX_PIX_FMT_OFFSET,
                ffi::AV_PIX_FMT_YUV420P,
            );
            ffi::write_at::<ffi::AVRational>(base, ffi::AVCODECCTX_TIME_BASE_OFFSET, enc_time_base);
            ffi::write_at::<ffi::AVRational>(base, ffi::AVCODECCTX_FRAMERATE_OFFSET, enc_framerate);
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_GOP_SIZE_OFFSET, gop_i32);

            let oformat: *const ffi::AVOutputFormat =
                ffi::read_at(out_guard.ptr.cast::<u8>(), ffi::AVFORMATCTX_OFORMAT_OFFSET);
            if !oformat.is_null() {
                let oflags: c_int =
                    ffi::read_at(oformat.cast::<u8>(), ffi::AVOUTPUTFORMAT_FLAGS_OFFSET);
                if (oflags & ffi::AVFMT_GLOBALHEADER) != 0 {
                    let cflags: c_int = ffi::read_at(base, ffi::AVCODECCTX_FLAGS_OFFSET);
                    ffi::write_at::<c_int>(
                        base,
                        ffi::AVCODECCTX_FLAGS_OFFSET,
                        cflags | ffi::AV_CODEC_FLAG_GLOBAL_HEADER,
                    );
                }
            }
        }

        // Exercise av_opt_set cleanly (single-thread deterministic encoding for bounded clips).
        // SAFETY: `enc_guard.ptr` has AVClass as first field; `"threads"` and `"1"` are NUL-terminated.
        let opt_rc = unsafe {
            (self.api.av_opt_set)(
                enc_guard.ptr.cast::<c_void>(),
                c"threads".as_ptr(),
                c"1".as_ptr(),
                0,
            )
        };
        self.check_rc("av_opt_set(threads=1)", opt_rc)?;

        // SAFETY: `enc_guard.ptr` is configured for `encoder`.
        let open_rc = unsafe { (self.api.avcodec_open2)(enc_guard.ptr, encoder, null_mut()) };
        self.check_rc("avcodec_open2(encoder)", open_rc)?;

        // SAFETY: `out_guard.ptr` is an allocated output AVFormatContext.
        let stream = unsafe { (self.api.avformat_new_stream)(out_guard.ptr, null()) };
        if stream.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "avformat_new_stream",
                code: -1,
                detail: "returned null AVStream".into(),
            });
        }

        // SAFETY: `stream` is owned by `out_guard.ptr`; `codecpar` was allocated by `avformat_new_stream`.
        let (stream_index, stream_codecpar) = unsafe {
            let sbase = stream.cast::<u8>();
            ffi::write_at::<ffi::AVRational>(sbase, ffi::AVSTREAM_TIME_BASE_OFFSET, enc_time_base);
            ffi::write_at::<ffi::AVRational>(
                sbase,
                ffi::AVSTREAM_AVG_FRAME_RATE_OFFSET,
                enc_framerate,
            );
            let idx: c_int = ffi::read_at(sbase, ffi::AVSTREAM_INDEX_OFFSET);
            let cp: *mut ffi::AVCodecParameters =
                ffi::read_at(sbase, ffi::AVSTREAM_CODECPAR_OFFSET);
            (idx, cp)
        };
        if stream_codecpar.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "avformat_new_stream",
                code: -1,
                detail: "stream->codecpar is null".into(),
            });
        }

        // SAFETY: Copies opened encoder parameters to muxer stream parameters.
        let par_rc =
            unsafe { (self.api.avcodec_parameters_from_context)(stream_codecpar, enc_guard.ptr) };
        self.check_rc("avcodec_parameters_from_context", par_rc)?;

        // Open AVIO file handle when the output format does not set AVFMT_NOFILE.
        // SAFETY: Reading `oformat->flags` and calling `avio_open` into `fmt_ctx->pb`.
        let needs_avio = unsafe {
            let oformat: *const ffi::AVOutputFormat =
                ffi::read_at(out_guard.ptr.cast::<u8>(), ffi::AVFORMATCTX_OFORMAT_OFFSET);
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
            // SAFETY: `c_out_path` is NUL-terminated; `pb` receives opened AVIOContext.
            let io_rc =
                unsafe { (self.api.avio_open)(&mut pb, c_out_path.as_ptr(), ffi::AVIO_FLAG_WRITE) };
            self.check_rc("avio_open", io_rc)?;
            // SAFETY: Storing `pb` into `out_guard.ptr->pb` so `OutputCtxGuard` closes it via `avio_closep`.
            unsafe {
                ffi::write_at::<*mut ffi::AVIOContext>(
                    out_guard.ptr.cast::<u8>(),
                    ffi::AVFORMATCTX_PB_OFFSET,
                    pb,
                );
            }
            out_guard.owns_pb = true;
        }

        // SAFETY: Writes container header; may update `stream->time_base`.
        let hdr_rc = unsafe { (self.api.avformat_write_header)(out_guard.ptr, null_mut()) };
        self.check_rc("avformat_write_header", hdr_rc)?;

        // SAFETY: Read finalized `stream->time_base` after `avformat_write_header`.
        let stream_time_base: ffi::AVRational =
            unsafe { ffi::read_at(stream.cast::<u8>(), ffi::AVSTREAM_TIME_BASE_OFFSET) };

        let frame_guard = FrameGuard::alloc(&self.api)?;
        let pkt_guard = PacketGuard::alloc(&self.api)?;

        // SAFETY: Configuring AVFrame dimensions/format and allocating reusable reference-counted plane buffers.
        unsafe {
            let fbase = frame_guard.ptr.cast::<u8>();
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_FORMAT_OFFSET, ffi::AV_PIX_FMT_YUV420P);
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_WIDTH_OFFSET, width_i32);
            ffi::write_at::<c_int>(fbase, ffi::AVFRAME_HEIGHT_OFFSET, height_i32);
        }
        // SAFETY: `width`, `height`, and `format` are set on `frame_guard.ptr`.
        let buf_rc = unsafe { (self.api.av_frame_get_buffer)(frame_guard.ptr, 0) };
        self.check_rc("av_frame_get_buffer", buf_rc)?;

        for (idx, vf) in frames.iter().enumerate() {
            // SAFETY: Ensures frame buffers are uniquely owned before overwriting plane bytes.
            let w_rc = unsafe { (self.api.av_frame_make_writable)(frame_guard.ptr) };
            self.check_rc("av_frame_make_writable", w_rc)?;

            copy_yuv420_into_avframe(frame_guard.ptr, vf)?;
            // SAFETY: Monotonic frame PTS in `enc_time_base` units.
            unsafe {
                ffi::write_at::<i64>(
                    frame_guard.ptr.cast::<u8>(),
                    ffi::AVFRAME_PTS_OFFSET,
                    idx as i64,
                );
            }

            // SAFETY: Submits frame to opened encoder.
            let send_rc = unsafe { (self.api.avcodec_send_frame)(enc_guard.ptr, frame_guard.ptr) };
            self.check_rc("avcodec_send_frame", send_rc)?;

            self.drain_encoded_packets(
                enc_guard.ptr,
                pkt_guard.ptr,
                out_guard.ptr,
                stream_index,
                enc_time_base,
                stream_time_base,
            )?;
        }

        // Flush delayed encoder packets.
        // SAFETY: Passing null frame flushes the encoder.
        let flush_rc = unsafe { (self.api.avcodec_send_frame)(enc_guard.ptr, null()) };
        self.check_rc("avcodec_send_frame(flush)", flush_rc)?;
        self.drain_encoded_packets(
            enc_guard.ptr,
            pkt_guard.ptr,
            out_guard.ptr,
            stream_index,
            enc_time_base,
            stream_time_base,
        )?;

        // SAFETY: Finalizes container output file.
        let trailer_rc = unsafe { (self.api.av_write_trailer)(out_guard.ptr) };
        self.check_rc("av_write_trailer", trailer_rc)?;

        // Explicitly close AVIO before returning so callers see flushed file immediately.
        out_guard.close_pb_now(&self.api)?;
        Ok(())
    }

    fn drain_encoded_packets(
        &self,
        enc_ctx: *mut ffi::AVCodecContext,
        pkt: *mut ffi::AVPacket,
        fmt_ctx: *mut ffi::AVFormatContext,
        stream_index: c_int,
        enc_tb: ffi::AVRational,
        stream_tb: ffi::AVRational,
    ) -> Result<(), FfmpegError> {
        loop {
            // SAFETY: `enc_ctx` and `pkt` are valid allocated FFmpeg objects.
            let rc = unsafe { (self.api.avcodec_receive_packet)(enc_ctx, pkt) };
            if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
                return Ok(());
            }
            self.check_rc("avcodec_receive_packet", rc)?;

            // SAFETY: Rescales packet timestamps to stream timebase and writes interleaved packet.
            unsafe {
                (self.api.av_packet_rescale_ts)(pkt, enc_tb, stream_tb);
                ffi::write_at::<c_int>(
                    pkt.cast::<u8>(),
                    ffi::AVPACKET_STREAM_INDEX_OFFSET,
                    stream_index,
                );
                let write_rc = (self.api.av_interleaved_write_frame)(fmt_ctx, pkt);
                (self.api.av_packet_unref)(pkt);
                self.check_rc("av_interleaved_write_frame", write_rc)?;
            }
        }
    }

    /// Demuxes the best video stream from `in_path` and decodes planar YUV 4:2:0 `VideoFrame`s in-process.
    pub fn demux_decode_yuv420_from_file(
        &self,
        in_path: &Path,
        limits: &DecodeLimits,
    ) -> Result<Vec<VideoFrame>, FfmpegError> {
        if !in_path.is_file() {
            return Err(FfmpegError::InvalidInput(format!(
                "input media file does not exist: {}",
                in_path.display()
            )));
        }
        let meta = std::fs::metadata(in_path)
            .map_err(|e| FfmpegError::InvalidInput(format!("metadata failed: {e}")))?;
        if usize::try_from(meta.len()).unwrap_or(usize::MAX) > limits.max_bytes {
            return Err(FfmpegError::LimitsExceeded(format!(
                "input file size {} bytes exceeds DecodeLimits max_bytes {}",
                meta.len(),
                limits.max_bytes
            )));
        }

        let c_in_path = path_to_cstring(in_path)?;
        let in_guard = InputCtxGuard::open(&self.api, &c_in_path)?;

        // SAFETY: Populates stream info on opened input `AVFormatContext`.
        let info_rc = unsafe { (self.api.avformat_find_stream_info)(in_guard.ptr, null_mut()) };
        self.check_rc("avformat_find_stream_info", info_rc)?;

        // SAFETY: Finds best video stream index without overriding decoder selection.
        let stream_idx = unsafe {
            (self.api.av_find_best_stream)(
                in_guard.ptr,
                ffi::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                null_mut(),
                0,
            )
        };
        if stream_idx < 0 {
            return Err(FfmpegError::FfmpegCall {
                op: "av_find_best_stream",
                code: stream_idx,
                detail: self.strerror(stream_idx),
            });
        }

        // SAFETY: Validates `stream_idx < nb_streams` and reads `stream->codecpar`.
        let (codecpar, codec_id, par_w, par_h) = unsafe {
            let fbase = in_guard.ptr.cast::<u8>();
            let nb_streams: c_uint = ffi::read_at(fbase, ffi::AVFORMATCTX_NB_STREAMS_OFFSET);
            if (stream_idx as u32) >= nb_streams {
                return Err(FfmpegError::InvalidInput(
                    "stream index out of range".into(),
                ));
            }
            let streams_ptr: *const *mut ffi::AVStream =
                ffi::read_at(fbase, ffi::AVFORMATCTX_STREAMS_OFFSET);
            let stream = *streams_ptr.add(stream_idx as usize);
            if stream.is_null() {
                return Err(FfmpegError::InvalidInput("null AVStream pointer".into()));
            }
            let cp: *mut ffi::AVCodecParameters =
                ffi::read_at(stream.cast::<u8>(), ffi::AVSTREAM_CODECPAR_OFFSET);
            if cp.is_null() {
                return Err(FfmpegError::InvalidInput(
                    "null AVCodecParameters pointer".into(),
                ));
            }
            let cp_base = cp.cast::<u8>();
            let cid: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_CODEC_ID_OFFSET);
            let w: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_WIDTH_OFFSET);
            let h: c_int = ffi::read_at(cp_base, ffi::AVCODECPAR_HEIGHT_OFFSET);
            (cp, cid, w, h)
        };

        if par_w <= 0 || par_h <= 0 {
            return Err(FfmpegError::InvalidInput(format!(
                "invalid stream dimensions {par_w}x{par_h}"
            )));
        }
        limits
            .check_dimensions(par_w as u32, par_h as u32, 4)
            .map_err(FfmpegError::LimitsExceeded)?;

        // SAFETY: Looks up LGPL decoder by codec_id from demuxed stream parameters.
        let decoder = unsafe { (self.api.avcodec_find_decoder)(codec_id) };
        if decoder.is_null() {
            return Err(FfmpegError::InvalidInput(format!(
                "decoder not found for codec_id={codec_id}"
            )));
        }

        let dec_guard = CodecCtxGuard::alloc(&self.api, decoder)?;
        // SAFETY: Copies demuxer stream parameters into decoder context.
        let to_ctx_rc =
            unsafe { (self.api.avcodec_parameters_to_context)(dec_guard.ptr, codecpar) };
        self.check_rc("avcodec_parameters_to_context", to_ctx_rc)?;

        // SAFETY: Opens decoder context.
        let open_rc = unsafe { (self.api.avcodec_open2)(dec_guard.ptr, decoder, null_mut()) };
        self.check_rc("avcodec_open2(decoder)", open_rc)?;

        let pkt_guard = PacketGuard::alloc(&self.api)?;
        let frame_guard = FrameGuard::alloc(&self.api)?;
        let mut out_frames = Vec::new();

        loop {
            // SAFETY: Reads next demuxed packet from container.
            let read_rc = unsafe { (self.api.av_read_frame)(in_guard.ptr, pkt_guard.ptr) };
            if read_rc == ffi::AVERROR_EOF {
                break;
            }
            self.check_rc("av_read_frame", read_rc)?;

            // SAFETY: Reads `pkt->stream_index` and unrefs `pkt` at end of iteration.
            let pkt_stream: c_int = unsafe {
                ffi::read_at(
                    pkt_guard.ptr.cast::<u8>(),
                    ffi::AVPACKET_STREAM_INDEX_OFFSET,
                )
            };
            if pkt_stream == stream_idx {
                // SAFETY: Sends packet to opened decoder.
                let send_rc =
                    unsafe { (self.api.avcodec_send_packet)(dec_guard.ptr, pkt_guard.ptr) };
                // SAFETY: Always unref packet after `avcodec_send_packet`.
                unsafe { (self.api.av_packet_unref)(pkt_guard.ptr) };
                self.check_rc("avcodec_send_packet", send_rc)?;
                self.drain_decoded_frames(dec_guard.ptr, frame_guard.ptr, limits, &mut out_frames)?;
            } else {
                // SAFETY: Unref packets belonging to non-selected streams.
                unsafe { (self.api.av_packet_unref)(pkt_guard.ptr) };
            }
        }

        // Flush delayed decoder frames.
        // SAFETY: Passing null packet flushes the decoder.
        let flush_rc = unsafe { (self.api.avcodec_send_packet)(dec_guard.ptr, null()) };
        self.check_rc("avcodec_send_packet(flush)", flush_rc)?;
        self.drain_decoded_frames(dec_guard.ptr, frame_guard.ptr, limits, &mut out_frames)?;

        if out_frames.is_empty() {
            return Err(FfmpegError::InvalidInput(
                "demux/decode produced 0 video frames".into(),
            ));
        }

        Ok(out_frames)
    }

    fn drain_decoded_frames(
        &self,
        dec_ctx: *mut ffi::AVCodecContext,
        frame: *mut ffi::AVFrame,
        limits: &DecodeLimits,
        out_frames: &mut Vec<VideoFrame>,
    ) -> Result<(), FfmpegError> {
        loop {
            // SAFETY: `dec_ctx` and `frame` are valid FFmpeg objects.
            let rc = unsafe { (self.api.avcodec_receive_frame)(dec_ctx, frame) };
            if rc == ffi::AVERROR_EAGAIN || rc == ffi::AVERROR_EOF {
                return Ok(());
            }
            self.check_rc("avcodec_receive_frame", rc)?;

            if (out_frames.len() as u64) >= limits.max_frames {
                // SAFETY: Release frame buffer reference before returning error.
                unsafe { (self.api.av_frame_unref)(frame) };
                return Err(FfmpegError::LimitsExceeded(format!(
                    "decoded frame count exceeds DecodeLimits max_frames {}",
                    limits.max_frames
                )));
            }

            let vf_res = extract_yuv420_from_avframe(frame, limits, out_frames.len() as i64);
            // SAFETY: Unreference decoded AVFrame buffers before next receive call.
            unsafe { (self.api.av_frame_unref)(frame) };
            out_frames.push(vf_res?);
        }
    }
}

/// Queries cached LGPL FFmpeg library versions and configuration.
pub fn library_info() -> Result<FfmpegLibraryInfo, FfmpegError> {
    Ok(FfmpegNative::global()?.info().clone())
}

/// Encodes and muxes planar YUV 4:2:0 frames to `out_path` via the global LGPL FFmpeg handle.
pub fn encode_mux_yuv420_to_file(
    frames: &[VideoFrame],
    out_path: &Path,
    config: &EncodeConfig,
) -> Result<(), FfmpegError> {
    FfmpegNative::global()?.encode_mux_yuv420_to_file(frames, out_path, config)
}

/// Demuxes and decodes planar YUV 4:2:0 frames from `in_path` via the global LGPL FFmpeg handle.
pub fn demux_decode_yuv420_from_file(
    in_path: &Path,
    limits: &DecodeLimits,
) -> Result<Vec<VideoFrame>, FfmpegError> {
    FfmpegNative::global()?.demux_decode_yuv420_from_file(in_path, limits)
}

fn parse_royalty_free_video_codec(name: &str) -> Result<crate::codec::VideoCodec, FfmpegError> {
    match name.to_ascii_lowercase().as_str() {
        "ffv1" => Ok(crate::codec::VideoCodec::Ffv1),
        "mjpeg" => Ok(crate::codec::VideoCodec::Mjpeg),
        "vp9" | "libvpx-vp9" | "libvpx_vp9" => Ok(crate::codec::VideoCodec::Vp9),
        "vp8" | "libvpx" => Ok(crate::codec::VideoCodec::Vp8),
        "av1" | "libsvtav1" => Ok(crate::codec::VideoCodec::Av1),
        other => Err(FfmpegError::InvalidInput(format!(
            "unsupported royalty-free video encoder `{other}`"
        ))),
    }
}

fn parse_royalty_free_audio_codec(name: &str) -> Result<crate::codec::AudioCodec, FfmpegError> {
    match name.to_ascii_lowercase().as_str() {
        "flac" => Ok(crate::codec::AudioCodec::Flac),
        "pcm_s16le" => Ok(crate::codec::AudioCodec::PcmS16Le),
        "pcm_f32le" => Ok(crate::codec::AudioCodec::PcmF32Le),
        "opus" | "libopus" => Ok(crate::codec::AudioCodec::Opus),
        "vorbis" | "libvorbis" => Ok(crate::codec::AudioCodec::Vorbis),
        other => Err(FfmpegError::InvalidInput(format!(
            "unsupported royalty-free audio encoder `{other}`"
        ))),
    }
}

fn map_codec_err(err: crate::codec::CodecError) -> FfmpegError {
    match err {
        crate::codec::CodecError::LimitsExceeded(msg) => FfmpegError::LimitsExceeded(msg),
        other => FfmpegError::InvalidInput(other.to_string()),
    }
}

fn map_container_err(err: crate::container::ContainerError) -> FfmpegError {
    match err {
        crate::container::ContainerError::LimitsExceeded(msg) => FfmpegError::LimitsExceeded(msg),
        other => FfmpegError::InvalidInput(other.to_string()),
    }
}

/// Encodes and muxes an interleaved [`AudioBuffer`] to `out_path` in-process using staged LGPL FFmpeg.
pub fn encode_mux_audio_to_file(
    audio: &AudioBuffer,
    out_path: &Path,
    config: &AudioEncodeConfig,
) -> Result<(), FfmpegError> {
    if audio.data.is_empty() {
        return Err(FfmpegError::InvalidInput(
            "audio buffer must not be empty".into(),
        ));
    }
    let codec = parse_royalty_free_audio_codec(&config.codec_name)?;
    let mut stream_cfg = crate::codec::AudioStreamConfig::encode(
        codec,
        config.sample_rate,
        config.channels,
        audio.format,
    );
    stream_cfg.bitrate_kbps = config.bitrate_kbps;

    let reg = crate::codec::CodecRegistry::probe_with(crate::codec::CodecPolicy {
        force_software_ffmpeg: true,
        allow_cisco_openh264: false,
    });
    let mut encoder = reg.open_audio_encoder(&stream_cfg).map_err(map_codec_err)?;
    let mut muxer = crate::container::Muxer::create(out_path, config.container_format.as_deref())
        .map_err(map_container_err)?;
    let stream_idx = muxer
        .add_audio_stream(&stream_cfg, encoder.extradata())
        .map_err(map_container_err)?;
    muxer.start().map_err(map_container_err)?;

    let src_tb = crate::codec::Rational::new(1, config.sample_rate.max(1) as i32);
    encoder.push_audio(audio).map_err(map_codec_err)?;
    encoder.finish().map_err(map_codec_err)?;

    let mut pkt_buf = Vec::new();
    while let Some(meta) = encoder.pull_packet(&mut pkt_buf).map_err(map_codec_err)? {
        let pkt = crate::codec::EncodedPacket {
            data: &pkt_buf,
            pts: meta.pts,
            dts: meta.dts,
            duration: meta.duration,
            is_keyframe: meta.is_keyframe,
        };
        muxer
            .write_packet(stream_idx, &pkt, src_tb)
            .map_err(map_container_err)?;
    }
    muxer.finish().map_err(map_container_err)?;
    Ok(())
}

/// Demuxes and decodes the first audio track from `in_path` in-process while enforcing `limits`.
pub fn demux_decode_audio_from_file(
    in_path: &Path,
    limits: &DecodeLimits,
) -> Result<AudioBuffer, FfmpegError> {
    let mut demux = crate::container::Demuxer::open(in_path, limits).map_err(map_container_err)?;
    let audio_track = demux
        .info()
        .first_audio()
        .ok_or_else(|| FfmpegError::InvalidInput("container has no audio stream".into()))?;
    let stream_idx = audio_track.stream_index;
    let cfg = demux
        .audio_stream_config(stream_idx, *limits)
        .map_err(map_container_err)?;

    let mut decoder = crate::codec::CodecRegistry::global()
        .open_audio_decoder(&cfg)
        .map_err(map_codec_err)?;
    let mut chunk = AudioBuffer {
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        format: cfg.sample_format,
        data: Vec::new(),
    };
    let mut combined: Option<AudioBuffer> = None;

    while let Some(pkt) = demux.next_packet().map_err(map_container_err)? {
        if pkt.stream_index != stream_idx {
            continue;
        }
        decoder
            .push_packet(&pkt.as_encoded())
            .map_err(map_codec_err)?;
        while decoder.pull_audio(&mut chunk).map_err(map_codec_err)? {
            match &mut combined {
                Some(acc) => acc.data.extend_from_slice(&chunk.data),
                None => combined = Some(chunk.clone()),
            }
        }
    }
    decoder.flush().map_err(map_codec_err)?;
    while decoder.pull_audio(&mut chunk).map_err(map_codec_err)? {
        match &mut combined {
            Some(acc) => acc.data.extend_from_slice(&chunk.data),
            None => combined = Some(chunk.clone()),
        }
    }

    combined
        .ok_or_else(|| FfmpegError::InvalidInput("demux/decode produced 0 audio samples".into()))
}

/// Encodes and muxes synchronized video frames and interleaved audio into a single container
/// (`out_path`) in-process using staged LGPL FFmpeg (`CodecRegistry` + `container::Muxer`).
pub fn encode_mux_av_to_file(
    frames: &[VideoFrame],
    audio: &AudioBuffer,
    out_path: &Path,
    video_config: &EncodeConfig,
    audio_config: &AudioEncodeConfig,
) -> Result<(), FfmpegError> {
    if frames.is_empty() {
        return Err(FfmpegError::InvalidInput(
            "frames slice must not be empty".into(),
        ));
    }
    if audio.data.is_empty() {
        return Err(FfmpegError::InvalidInput(
            "audio buffer must not be empty".into(),
        ));
    }
    if video_config.fps == 0 {
        return Err(FfmpegError::InvalidInput("fps must be > 0".into()));
    }
    if GPL_FORBIDDEN_ENCODERS
        .iter()
        .any(|&g| g.eq_ignore_ascii_case(&video_config.codec_name))
    {
        let info = library_info()?;
        return Err(FfmpegError::GplBuildRejected {
            configuration: format!("requested GPL encoder `{}`", video_config.codec_name),
            license: info.license,
        });
    }

    let vcodec = parse_royalty_free_video_codec(&video_config.codec_name)?;
    let acodec = parse_royalty_free_audio_codec(&audio_config.codec_name)?;

    let mut vcfg = crate::codec::VideoStreamConfig::encode(
        vcodec,
        frames[0].width,
        frames[0].height,
        video_config.fps,
    );
    vcfg.gop_size = Some(video_config.gop_size);

    let mut acfg = crate::codec::AudioStreamConfig::encode(
        acodec,
        audio_config.sample_rate,
        audio_config.channels,
        audio.format,
    );
    acfg.bitrate_kbps = audio_config.bitrate_kbps;

    let reg = crate::codec::CodecRegistry::probe_with(crate::codec::CodecPolicy {
        force_software_ffmpeg: true,
        allow_cisco_openh264: false,
    });
    let mut venc = reg.open_video_encoder(&vcfg).map_err(map_codec_err)?;
    let mut aenc = reg.open_audio_encoder(&acfg).map_err(map_codec_err)?;

    let fmt_name = video_config
        .container_format
        .as_deref()
        .or(audio_config.container_format.as_deref());
    let mut muxer =
        crate::container::Muxer::create(out_path, fmt_name).map_err(map_container_err)?;
    let v_idx = muxer
        .add_video_stream(&vcfg, venc.extradata())
        .map_err(map_container_err)?;
    let a_idx = muxer
        .add_audio_stream(&acfg, aenc.extradata())
        .map_err(map_container_err)?;
    muxer.start().map_err(map_container_err)?;

    let v_tb = vcfg.time_base;
    let a_tb = crate::codec::Rational::new(1, audio_config.sample_rate.max(1) as i32);
    let mut pkt_buf = Vec::new();

    for (idx, vf) in frames.iter().enumerate() {
        let mut frame = vf.clone();
        frame.pts = idx as i64;
        venc.push_frame(&frame).map_err(map_codec_err)?;
        while let Some(meta) = venc.pull_packet(&mut pkt_buf).map_err(map_codec_err)? {
            let pkt = crate::codec::EncodedPacket {
                data: &pkt_buf,
                pts: meta.pts,
                dts: meta.dts,
                duration: meta.duration,
                is_keyframe: meta.is_keyframe,
            };
            muxer
                .write_packet(v_idx, &pkt, v_tb)
                .map_err(map_container_err)?;
        }
    }
    venc.finish().map_err(map_codec_err)?;
    while let Some(meta) = venc.pull_packet(&mut pkt_buf).map_err(map_codec_err)? {
        let pkt = crate::codec::EncodedPacket {
            data: &pkt_buf,
            pts: meta.pts,
            dts: meta.dts,
            duration: meta.duration,
            is_keyframe: meta.is_keyframe,
        };
        muxer
            .write_packet(v_idx, &pkt, v_tb)
            .map_err(map_container_err)?;
    }

    aenc.push_audio(audio).map_err(map_codec_err)?;
    aenc.finish().map_err(map_codec_err)?;
    while let Some(meta) = aenc.pull_packet(&mut pkt_buf).map_err(map_codec_err)? {
        let pkt = crate::codec::EncodedPacket {
            data: &pkt_buf,
            pts: meta.pts,
            dts: meta.dts,
            duration: meta.duration,
            is_keyframe: meta.is_keyframe,
        };
        muxer
            .write_packet(a_idx, &pkt, a_tb)
            .map_err(map_container_err)?;
    }

    muxer.finish().map_err(map_container_err)?;
    Ok(())
}

fn path_to_cstring(path: &Path) -> Result<CString, FfmpegError> {
    let s = path
        .to_str()
        .ok_or_else(|| FfmpegError::InvalidInput("path is not valid UTF-8".into()))?;
    CString::new(s).map_err(|_| FfmpegError::InvalidInput("path contains NUL byte".into()))
}

fn copy_yuv420_into_avframe(frame: *mut ffi::AVFrame, src: &VideoFrame) -> Result<(), FfmpegError> {
    let w = src.width as usize;
    let h = src.height as usize;
    let (cw_u, ch_u) = VideoFrame::chroma_dimensions(src.width, src.height);
    let cw = cw_u as usize;
    let ch = ch_u as usize;

    // SAFETY: `frame` has allocated writable buffers for `AV_PIX_FMT_YUV420P` at `w x h`.
    unsafe {
        let base = frame.cast::<u8>();
        let data: [*mut u8; 8] = ffi::read_at(base, ffi::AVFRAME_DATA_OFFSET);
        let linesize: [c_int; 8] = ffi::read_at(base, ffi::AVFRAME_LINESIZE_OFFSET);

        copy_plane_into(data[0], linesize[0], &src.y, w, h)?;
        copy_plane_into(data[1], linesize[1], &src.u, cw, ch)?;
        copy_plane_into(data[2], linesize[2], &src.v, cw, ch)?;
    }
    Ok(())
}

unsafe fn copy_plane_into(
    dst_ptr: *mut u8,
    dst_stride: c_int,
    src_bytes: &[u8],
    row_width: usize,
    rows: usize,
) -> Result<(), FfmpegError> {
    if dst_ptr.is_null() || dst_stride < 0 || (dst_stride as usize) < row_width {
        return Err(FfmpegError::InvalidInput(format!(
            "invalid AVFrame linesize {dst_stride} for row width {row_width}"
        )));
    }
    let stride = dst_stride as usize;
    for r in 0..rows {
        let src_row = &src_bytes[r * row_width..(r + 1) * row_width];
        // SAFETY: `dst_ptr.add(r * stride)` is within the allocated AVFrame plane buffer of `rows * stride` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_ptr.add(r * stride), row_width);
        }
    }
    Ok(())
}

fn extract_yuv420_from_avframe(
    frame: *const ffi::AVFrame,
    limits: &DecodeLimits,
    fallback_pts: i64,
) -> Result<VideoFrame, FfmpegError> {
    // SAFETY: `frame` was just returned by `avcodec_receive_frame`.
    let (w_i32, h_i32, fmt, raw_pts, data, linesize) = unsafe {
        let base = frame.cast::<u8>();
        (
            ffi::read_at::<c_int>(base, ffi::AVFRAME_WIDTH_OFFSET),
            ffi::read_at::<c_int>(base, ffi::AVFRAME_HEIGHT_OFFSET),
            ffi::read_at::<c_int>(base, ffi::AVFRAME_FORMAT_OFFSET),
            ffi::read_at::<i64>(base, ffi::AVFRAME_PTS_OFFSET),
            ffi::read_at::<[*mut u8; 8]>(base, ffi::AVFRAME_DATA_OFFSET),
            ffi::read_at::<[c_int; 8]>(base, ffi::AVFRAME_LINESIZE_OFFSET),
        )
    };

    if fmt != ffi::AV_PIX_FMT_YUV420P {
        return Err(FfmpegError::InvalidInput(format!(
            "expected decoded AV_PIX_FMT_YUV420P (0), got {fmt}"
        )));
    }
    if w_i32 <= 0 || h_i32 <= 0 {
        return Err(FfmpegError::InvalidInput(format!(
            "invalid decoded frame dimensions {w_i32}x{h_i32}"
        )));
    }
    let width = w_i32 as u32;
    let height = h_i32 as u32;
    limits
        .check_dimensions(width, height, 4)
        .map_err(FfmpegError::LimitsExceeded)?;

    let w = width as usize;
    let h = height as usize;
    let (cw_u, ch_u) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw_u as usize;
    let ch = ch_u as usize;

    // SAFETY: Plane pointers `data[0..3]` remain valid until `av_frame_unref` after this function returns.
    let (y, u, v) = unsafe {
        (
            copy_plane_from(data[0], linesize[0], w, h)?,
            copy_plane_from(data[1], linesize[1], cw, ch)?,
            copy_plane_from(data[2], linesize[2], cw, ch)?,
        )
    };

    let pts = if raw_pts == ffi::AV_NOPTS_VALUE {
        fallback_pts
    } else {
        raw_pts
    };

    Ok(VideoFrame {
        width,
        height,
        y,
        u,
        v,
        pts,
    })
}

unsafe fn copy_plane_from(
    src_ptr: *const u8,
    src_stride: c_int,
    row_width: usize,
    rows: usize,
) -> Result<Vec<u8>, FfmpegError> {
    if src_ptr.is_null() {
        return Err(FfmpegError::InvalidInput(
            "decoded AVFrame plane pointer is null".into(),
        ));
    }
    let mut out = vec![0_u8; row_width * rows];
    if src_stride >= 0 {
        let stride = src_stride as usize;
        if stride < row_width {
            return Err(FfmpegError::InvalidInput(format!(
                "decoded AVFrame linesize {src_stride} < row_width {row_width}"
            )));
        }
        for r in 0..rows {
            // SAFETY: `src_ptr.add(r * stride)` points into valid AVFrame plane row of at least `row_width` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src_ptr.add(r * stride),
                    out.as_mut_ptr().add(r * row_width),
                    row_width,
                );
            }
        }
    } else {
        let abs_stride = src_stride.unsigned_abs() as usize;
        if abs_stride < row_width {
            return Err(FfmpegError::InvalidInput(format!(
                "decoded AVFrame negative linesize {src_stride} magnitude < row_width {row_width}"
            )));
        }
        for r in 0..rows {
            // SAFETY: Negative linesize addresses backwards from `src_ptr` in `abs_stride` steps.
            unsafe {
                let row_ptr = src_ptr.offset(-(r as isize) * (abs_stride as isize));
                std::ptr::copy_nonoverlapping(
                    row_ptr,
                    out.as_mut_ptr().add(r * row_width),
                    row_width,
                );
            }
        }
    }
    Ok(out)
}

// ============================================================================
// RAII FFmpeg resource guards (never leak on error paths)
// ============================================================================

struct CodecCtxGuard<'a> {
    api: &'a FfmpegApi,
    ptr: *mut ffi::AVCodecContext,
}

impl<'a> CodecCtxGuard<'a> {
    fn alloc(api: &'a FfmpegApi, codec: *const ffi::AVCodec) -> Result<Self, FfmpegError> {
        // SAFETY: `codec` is a valid static AVCodec pointer.
        let ptr = unsafe { (api.avcodec_alloc_context3)(codec) };
        if ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "avcodec_alloc_context3",
                code: -1,
                detail: "returned null".into(),
            });
        }
        Ok(Self { api, ptr })
    }
}

impl Drop for CodecCtxGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated with `avcodec_alloc_context3`.
            unsafe {
                (self.api.avcodec_free_context)(&mut self.ptr);
            }
        }
    }
}

struct FrameGuard<'a> {
    api: &'a FfmpegApi,
    ptr: *mut ffi::AVFrame,
}

impl<'a> FrameGuard<'a> {
    fn alloc(api: &'a FfmpegApi) -> Result<Self, FfmpegError> {
        // SAFETY: `av_frame_alloc` allocates an AVFrame with default fields.
        let ptr = unsafe { (api.av_frame_alloc)() };
        if ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "av_frame_alloc",
                code: -1,
                detail: "returned null".into(),
            });
        }
        Ok(Self { api, ptr })
    }
}

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated with `av_frame_alloc`.
            unsafe {
                (self.api.av_frame_free)(&mut self.ptr);
            }
        }
    }
}

struct PacketGuard<'a> {
    api: &'a FfmpegApi,
    ptr: *mut ffi::AVPacket,
}

impl<'a> PacketGuard<'a> {
    fn alloc(api: &'a FfmpegApi) -> Result<Self, FfmpegError> {
        // SAFETY: `av_packet_alloc` allocates an AVPacket with default fields.
        let ptr = unsafe { (api.av_packet_alloc)() };
        if ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "av_packet_alloc",
                code: -1,
                detail: "returned null".into(),
            });
        }
        Ok(Self { api, ptr })
    }
}

impl Drop for PacketGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated with `av_packet_alloc`.
            unsafe {
                (self.api.av_packet_free)(&mut self.ptr);
            }
        }
    }
}

struct OutputCtxGuard<'a> {
    api: &'a FfmpegApi,
    ptr: *mut ffi::AVFormatContext,
    owns_pb: bool,
}

impl<'a> OutputCtxGuard<'a> {
    fn new(
        api: &'a FfmpegApi,
        format_name: Option<&CStr>,
        filename: &CStr,
    ) -> Result<Self, FfmpegError> {
        let mut ptr: *mut ffi::AVFormatContext = null_mut();
        let fmt_ptr = format_name.map_or(null(), CStr::as_ptr);
        // SAFETY: Allocates output AVFormatContext; `fmt_ptr` and `filename` are NUL-terminated.
        let rc = unsafe {
            (api.avformat_alloc_output_context2)(&mut ptr, null(), fmt_ptr, filename.as_ptr())
        };
        if rc < 0 || ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "avformat_alloc_output_context2",
                code: rc,
                detail: "failed to allocate output AVFormatContext".into(),
            });
        }
        Ok(Self {
            api,
            ptr,
            owns_pb: false,
        })
    }

    fn close_pb_now(&mut self, api: &FfmpegApi) -> Result<(), FfmpegError> {
        if self.owns_pb && !self.ptr.is_null() {
            // SAFETY: `self.ptr->pb` was opened via `avio_open`; `avio_closep` sets it to null.
            let rc = unsafe {
                let pb_slot = self
                    .ptr
                    .cast::<u8>()
                    .add(ffi::AVFORMATCTX_PB_OFFSET)
                    .cast::<*mut ffi::AVIOContext>();
                (api.avio_closep)(pb_slot)
            };
            self.owns_pb = false;
            if rc < 0 {
                return Err(FfmpegError::FfmpegCall {
                    op: "avio_closep",
                    code: rc,
                    detail: "failed to close output AVIOContext".into(),
                });
            }
        }
        Ok(())
    }
}

impl Drop for OutputCtxGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if self.owns_pb {
                // SAFETY: Close owned AVIOContext opened with `avio_open`.
                unsafe {
                    let pb_slot = self
                        .ptr
                        .cast::<u8>()
                        .add(ffi::AVFORMATCTX_PB_OFFSET)
                        .cast::<*mut ffi::AVIOContext>();
                    let _ = (self.api.avio_closep)(pb_slot);
                }
                self.owns_pb = false;
            }
            // SAFETY: Frees AVFormatContext allocated by `avformat_alloc_output_context2`.
            unsafe {
                (self.api.avformat_free_context)(self.ptr);
            }
            self.ptr = null_mut();
        }
    }
}

struct InputCtxGuard<'a> {
    api: &'a FfmpegApi,
    ptr: *mut ffi::AVFormatContext,
}

impl<'a> InputCtxGuard<'a> {
    fn open(api: &'a FfmpegApi, filename: &CStr) -> Result<Self, FfmpegError> {
        let mut ptr: *mut ffi::AVFormatContext = null_mut();
        // SAFETY: Opens input file and allocates `ptr`.
        let rc =
            unsafe { (api.avformat_open_input)(&mut ptr, filename.as_ptr(), null(), null_mut()) };
        if rc < 0 || ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "avformat_open_input",
                code: rc,
                detail: "failed to open input media container".into(),
            });
        }
        Ok(Self { api, ptr })
    }
}

impl Drop for InputCtxGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Closes and frees input AVFormatContext opened by `avformat_open_input`.
            unsafe {
                (self.api.avformat_close_input)(&mut self.ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_synthetic_ffmpeg_headers(
        include_dir: &Path,
        extra_frame_pts_pad: usize,
        extra_ctx_width_pad: usize,
    ) {
        let avutil = include_dir.join("libavutil");
        let avcodec = include_dir.join("libavcodec");
        let avformat = include_dir.join("libavformat");
        let swscale = include_dir.join("libswscale");
        std::fs::create_dir_all(&avutil).unwrap();
        std::fs::create_dir_all(&avcodec).unwrap();
        std::fs::create_dir_all(&avformat).unwrap();
        std::fs::create_dir_all(&swscale).unwrap();

        std::fs::write(
            swscale.join("swscale.h"),
            r#"
#pragma once
#define SWS_BILINEAR 2
"#,
        )
        .unwrap();

        std::fs::write(
            avcodec.join("codec_id.h"),
            r#"
#pragma once
#define AV_CODEC_ID_MJPEG 7
#define AV_CODEC_ID_H264 27
#define AV_CODEC_ID_FFV1 33
#define AV_CODEC_ID_VP8 139
#define AV_CODEC_ID_VP9 166
#define AV_CODEC_ID_HEVC 172
#define AV_CODEC_ID_AV1 222
#define AV_CODEC_ID_PCM_S16LE 65536
#define AV_CODEC_ID_PCM_F32LE 65557
#define AV_CODEC_ID_AAC 86018
#define AV_CODEC_ID_VORBIS 86021
#define AV_CODEC_ID_FLAC 86028
#define AV_CODEC_ID_OPUS 86076
"#,
        )
        .unwrap();

        std::fs::write(
            avutil.join("channel_layout.h"),
            r#"
#pragma once
#include <stdint.h>
typedef struct AVChannelLayout {
    int order;
    int nb_channels;
    uint8_t _pad[16];
} AVChannelLayout;
"#,
        )
        .unwrap();

        let frame_pts_pad = 16 + extra_frame_pts_pad;
        std::fs::write(
            avutil.join("frame.h"),
            format!(
                r#"
#pragma once
#include <stdint.h>
#include <libavutil/channel_layout.h>
typedef struct AVRational {{ int num; int den; }} AVRational;
#define AV_PIX_FMT_YUV420P 0
#define AV_PIX_FMT_YUVJ420P 12
#define AVCOL_RANGE_MPEG 1
#define AVCOL_RANGE_JPEG 2
#define AVMEDIA_TYPE_VIDEO 0
#define AVMEDIA_TYPE_AUDIO 1
#define AV_NOPTS_VALUE ((int64_t)UINT64_C(0x8000000000000000))
#define AV_TIME_BASE 1000000
#define AV_SAMPLE_FMT_U8 0
#define AV_SAMPLE_FMT_S16 1
#define AV_SAMPLE_FMT_S32 2
#define AV_SAMPLE_FMT_FLT 3
#define AV_SAMPLE_FMT_DBL 4
#define AV_SAMPLE_FMT_U8P 5
#define AV_SAMPLE_FMT_S16P 6
#define AV_SAMPLE_FMT_S32P 7
#define AV_SAMPLE_FMT_FLTP 8
#define AV_SAMPLE_FMT_DBLP 9
#define AVERROR(e) (-(e))
#define AVERROR_EOF (-541478725)
typedef struct AVFrame {{
    uint8_t *data[8];
    int linesize[8];
    uint8_t **extended_data;
    int width;
    int height;
    int nb_samples;
    int format;
    uint8_t _pad2[{frame_pts_pad}];
    int64_t pts;
    uint8_t _pad3[36];
    int sample_rate;
    uint8_t _pad4[96];
    int color_range;
    int color_primaries;
    int color_trc;
    int colorspace;
    uint8_t _pad5[88];
    AVChannelLayout ch_layout;
}} AVFrame;
"#
            ),
        )
        .unwrap();

        std::fs::write(
            avcodec.join("packet.h"),
            r#"
#pragma once
#include <stdint.h>
#define AV_PKT_FLAG_KEY 1
typedef struct AVPacket {
    uint8_t _pad0[8];
    int64_t pts;
    int64_t dts;
    uint8_t *data;
    int size;
    int stream_index;
    int flags;
    uint8_t _pad1[20];
    int64_t duration;
} AVPacket;
"#,
        )
        .unwrap();

        let ctx_width_pad = 4 + extra_ctx_width_pad;
        std::fs::write(
            avcodec.join("avcodec.h"),
            format!(
                r#"
#pragma once
#include <stdint.h>
#include <libavutil/frame.h>
#define AV_CODEC_FLAG_GLOBAL_HEADER (1 << 22)
#define AV_CODEC_CONFIG_SAMPLE_FORMAT 3
#define AV_INPUT_BUFFER_PADDING_SIZE 64
typedef struct AVCodecContext {{
    uint8_t _pad0[56];
    int64_t bit_rate;
    int flags;
    uint8_t _pad_ext[4];
    uint8_t *extradata;
    int extradata_size;
    AVRational time_base;
    uint8_t _pad2[8];
    AVRational framerate;
    uint8_t _pad3[{ctx_width_pad}];
    int width;
    int height;
    uint8_t _pad4[16];
    int pix_fmt;
    uint8_t _pad5[192];
    int gop_size;
    uint8_t _pad6[8];
    int sample_rate;
    int sample_fmt;
    AVChannelLayout ch_layout;
    int frame_size;
}} AVCodecContext;
"#
            ),
        )
        .unwrap();

        std::fs::write(
            avcodec.join("codec_par.h"),
            r#"
#pragma once
#include <stdint.h>
#include <libavutil/channel_layout.h>
typedef struct AVCodecParameters {
    int codec_type;
    int codec_id;
    uint8_t _pad0[8];
    uint8_t *extradata;
    int extradata_size;
    uint8_t _pad1[16];
    int format;
    int64_t bit_rate;
    uint8_t _pad2[16];
    int width;
    int height;
    uint8_t _pad3[20];
    int color_range;
    int color_primaries;
    int color_trc;
    int color_space;
    uint8_t _pad4[12];
    AVChannelLayout ch_layout;
    int sample_rate;
    uint8_t _pad5[4];
    int frame_size;
} AVCodecParameters;
"#,
        )
        .unwrap();

        std::fs::write(
            avcodec.join("bsf.h"),
            r#"
#pragma once
#include <stdint.h>
#include <libavutil/frame.h>
#include <libavcodec/codec_par.h>
typedef struct AVBSFContext {
    uint8_t _pad0[24];
    AVCodecParameters *par_in;
    AVCodecParameters *par_out;
    AVRational time_base_in;
    AVRational time_base_out;
} AVBSFContext;
"#,
        )
        .unwrap();

        std::fs::write(
            avformat.join("avformat.h"),
            r#"
#pragma once
#include <stdint.h>
#include <libavutil/frame.h>
#include <libavcodec/codec_par.h>
#define AVIO_FLAG_WRITE 2
#define AVFMT_NOFILE 0x0001
#define AVFMT_GLOBALHEADER 0x0040
#define AVSEEK_FLAG_BACKWARD 1
typedef struct AVIOContext {
    const void *av_class;
    unsigned char *buffer;
} AVIOContext;
typedef struct AVInputFormat {
    const char *name;
} AVInputFormat;
typedef struct AVOutputFormat {
    uint8_t _pad0[44];
    int flags;
} AVOutputFormat;
typedef struct AVStream {
    uint8_t _pad0[8];
    int index;
    uint8_t _pad1[4];
    AVCodecParameters *codecpar;
    uint8_t _pad2[8];
    AVRational time_base;
    uint8_t _pad2b[8];
    int64_t duration;
    int64_t nb_frames;
    uint8_t _pad3[24];
    AVRational avg_frame_rate;
} AVStream;
typedef struct AVFormatContext {
    uint8_t _pad0[8];
    const AVInputFormat *iformat;
    const AVOutputFormat *oformat;
    uint8_t _pad1[8];
    AVIOContext *pb;
    uint8_t _pad2[4];
    unsigned int nb_streams;
    AVStream **streams;
    uint8_t _pad3[48];
    int64_t duration;
} AVFormatContext;
"#,
        )
        .unwrap();
    }

    #[test]
    fn resolve_lib_dir_supports_lib_and_bin_and_prefers_platform_default() {
        let tmp = TempProbeDir::create(Path::new("resolve_lib_dir")).unwrap();

        // Both bin/ (empty, e.g. only ffmpeg CLI on Linux) and lib/ (has shared libs) exist.
        let root_lib = tmp.0.join("root_lib");
        std::fs::create_dir_all(root_lib.join("bin")).unwrap();
        std::fs::create_dir_all(root_lib.join("lib")).unwrap();
        for fname in LIB_FILENAMES {
            std::fs::write(root_lib.join("lib").join(fname), b"fake").unwrap();
        }
        let (found_dir, paths) = resolve_lib_dir(&root_lib).unwrap();
        assert_eq!(found_dir, root_lib.join("lib"));
        assert_eq!(paths.len(), LIB_FILENAMES.len());

        // Fallback to bin/ when libraries live in bin/.
        let root_bin = tmp.0.join("root_bin");
        std::fs::create_dir_all(root_bin.join("bin")).unwrap();
        for fname in LIB_FILENAMES {
            std::fs::write(root_bin.join("bin").join(fname), b"fake").unwrap();
        }
        let (found_bin, _) = resolve_lib_dir(&root_bin).unwrap();
        assert_eq!(found_bin, root_bin.join("bin"));

        // Corrupt .so files in lib/ must proceed to dlopen and fail with LibraryLoad (not MissingDirectory).
        let err = FfmpegNative::load_from_dir(&root_lib)
            .err()
            .expect("corrupt lib must fail");
        assert!(
            matches!(err, FfmpegError::LibraryLoad { ref path, .. } if path.starts_with(root_lib.join("lib"))),
            "expected LibraryLoad under lib/, got {err:?}"
        );
    }

    #[test]
    fn verify_struct_layout_fails_clearly_when_headers_absent() {
        let tmp = TempProbeDir::create(Path::new("missing_hdrs")).unwrap();

        // 1. Missing include/ directory altogether.
        let err_no_inc = verify_struct_layout_against_headers(&tmp.0)
            .expect_err("missing include/ must fail clearly");
        assert!(
            matches!(err_no_inc, FfmpegError::StructLayoutCheckFailed { ref reason, .. } if reason.contains("absent")),
            "unexpected error: {err_no_inc:?}"
        );

        // 2. Partial include/ directory missing libavformat/avformat.h.
        let partial = tmp.0.join("partial");
        write_synthetic_ffmpeg_headers(&partial.join("include"), 0, 0);
        std::fs::remove_file(partial.join("include/libavformat/avformat.h")).unwrap();
        let err_partial = verify_struct_layout_against_headers(&partial)
            .expect_err("missing avformat.h must fail clearly");
        assert!(
            matches!(err_partial, FfmpegError::StructLayoutCheckFailed { ref reason, .. } if reason.contains("libavformat/avformat.h")),
            "unexpected error: {err_partial:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn verify_struct_layout_matches_valid_headers_and_catches_mutated_offsets() {
        let tmp = TempProbeDir::create(Path::new("offsetof_check")).unwrap();

        // Valid matching headers must pass the real compiled C offsetof probe (both from SDK root and from lib/ subdir).
        let valid_root = tmp.0.join("valid");
        write_synthetic_ffmpeg_headers(&valid_root.join("include"), 0, 0);
        std::fs::create_dir_all(valid_root.join("lib")).unwrap();
        verify_struct_layout_against_headers(&valid_root)
            .expect("matching FFmpeg C headers must pass offsetof check");
        verify_struct_layout_against_headers(&valid_root.join("lib"))
            .expect("direct lib/ subdir layout must locate sibling ../include headers");

        // Mutated headers with shifted AVFrame.pts and AVCodecContext.width must fail and name both fields.
        let mutated_root = tmp.0.join("mutated");
        write_synthetic_ffmpeg_headers(&mutated_root.join("include"), 8, 4);
        let err = verify_struct_layout_against_headers(&mutated_root)
            .expect_err("shifted struct offsets must fail offsetof check");
        match err {
            FfmpegError::StructLayoutCheckFailed { reason, .. } => {
                assert!(
                    reason.contains("AVFrame.pts"),
                    "expected mismatch to report AVFrame.pts, got: {reason}"
                );
                assert!(
                    reason.contains("AVCodecContext.width"),
                    "expected mismatch to report AVCodecContext.width, got: {reason}"
                );
            }
            other => panic!("expected StructLayoutCheckFailed, got {other:?}"),
        }
    }

    #[test]
    fn validate_library_policy_requires_exact_major_match() {
        let ok_ver = |major| FfmpegVersion {
            major,
            minor: 1,
            micro: 100,
        };
        let cfgs = ["--enable-shared --disable-gpl"; 3];
        let lic = "LGPL version 2.1 or later";

        validate_library_policy(
            ok_ver(EXPECTED_AVUTIL_MAJOR),
            ok_ver(EXPECTED_AVCODEC_MAJOR),
            ok_ver(EXPECTED_AVFORMAT_MAJOR),
            ok_ver(EXPECTED_SWSCALE_MAJOR),
            ok_ver(EXPECTED_SWRESAMPLE_MAJOR),
            cfgs,
            lic,
        )
        .expect("exact major match must pass");

        // Reject both older (<) and newer (>) majors for every checked library.
        for delta in [-1_i32, 1_i32] {
            let bump = |m: u32| (m as i32 + delta) as u32;
            let cases = [
                (
                    "avutil",
                    EXPECTED_AVUTIL_MAJOR,
                    validate_library_policy(
                        ok_ver(bump(EXPECTED_AVUTIL_MAJOR)),
                        ok_ver(EXPECTED_AVCODEC_MAJOR),
                        ok_ver(EXPECTED_AVFORMAT_MAJOR),
                        ok_ver(EXPECTED_SWSCALE_MAJOR),
                        ok_ver(EXPECTED_SWRESAMPLE_MAJOR),
                        cfgs,
                        lic,
                    ),
                ),
                (
                    "avcodec",
                    EXPECTED_AVCODEC_MAJOR,
                    validate_library_policy(
                        ok_ver(EXPECTED_AVUTIL_MAJOR),
                        ok_ver(bump(EXPECTED_AVCODEC_MAJOR)),
                        ok_ver(EXPECTED_AVFORMAT_MAJOR),
                        ok_ver(EXPECTED_SWSCALE_MAJOR),
                        ok_ver(EXPECTED_SWRESAMPLE_MAJOR),
                        cfgs,
                        lic,
                    ),
                ),
                (
                    "avformat",
                    EXPECTED_AVFORMAT_MAJOR,
                    validate_library_policy(
                        ok_ver(EXPECTED_AVUTIL_MAJOR),
                        ok_ver(EXPECTED_AVCODEC_MAJOR),
                        ok_ver(bump(EXPECTED_AVFORMAT_MAJOR)),
                        ok_ver(EXPECTED_SWSCALE_MAJOR),
                        ok_ver(EXPECTED_SWRESAMPLE_MAJOR),
                        cfgs,
                        lic,
                    ),
                ),
                (
                    "swscale",
                    EXPECTED_SWSCALE_MAJOR,
                    validate_library_policy(
                        ok_ver(EXPECTED_AVUTIL_MAJOR),
                        ok_ver(EXPECTED_AVCODEC_MAJOR),
                        ok_ver(EXPECTED_AVFORMAT_MAJOR),
                        ok_ver(bump(EXPECTED_SWSCALE_MAJOR)),
                        ok_ver(EXPECTED_SWRESAMPLE_MAJOR),
                        cfgs,
                        lic,
                    ),
                ),
                (
                    "swresample",
                    EXPECTED_SWRESAMPLE_MAJOR,
                    validate_library_policy(
                        ok_ver(EXPECTED_AVUTIL_MAJOR),
                        ok_ver(EXPECTED_AVCODEC_MAJOR),
                        ok_ver(EXPECTED_AVFORMAT_MAJOR),
                        ok_ver(EXPECTED_SWSCALE_MAJOR),
                        ok_ver(bump(EXPECTED_SWRESAMPLE_MAJOR)),
                        cfgs,
                        lic,
                    ),
                ),
            ];
            for (expected_lib, expected_major, res) in cases {
                let err = res.expect_err("non-exact major version must be rejected");
                assert!(
                    matches!(
                        err,
                        FfmpegError::UnsupportedVersion {
                            library,
                            expected_major: em,
                            ..
                        } if library == expected_lib && em == expected_major
                    ),
                    "unexpected error for {expected_lib} delta={delta}: {err:?}"
                );
                assert!(
                    err.to_string().contains("expected major =="),
                    "display message should state exact major requirement: {err}"
                );
            }
        }
    }

    #[test]
    fn temp_probe_dir_fails_if_exists_and_is_mode_0700() {
        let tmp = TempProbeDir::create(Path::new("probe_dir_security")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::symlink_metadata(&tmp.0)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o700,
                "probe temp dir must be created with mode 0o700"
            );
        }
        // Negative control: creating at a pre-existing path must fail atomically (never reuse).
        let err = TempProbeDir::create_at(tmp.0.clone(), Path::new("probe_dir_security"))
            .err()
            .expect("pre-existing probe dir path must fail");
        assert!(
            matches!(err, FfmpegError::StructLayoutCheckFailed { .. }),
            "expected StructLayoutCheckFailed on collision, got {err:?}"
        );
    }
}
