//! Thin dynamic C-ABI loader and safe Rust bridge for staged LGPL FFmpeg 9.1 (`shared/native/ffmpeg-lgpl-9.1`).
//!
//! Resolves the native FFmpeg directory via `foundation::native::NativeLocator` (`NativeLib::Ffmpeg` /
//! `BROADSWORD_FFMPEG_DIR` / `native_ffmpeg_dir` in `broadsword.toml`), dynamically loads the shared
//! libraries in topological dependency order (`avutil` -> `swresample` -> `swscale` -> `avcodec` -> `avformat`),
//! verifies LGPL-only build configuration (`--enable-gpl` rejected) and minimum ABI majors, and exposes
//! safe in-process YUV 4:2:0 encode/mux and demux/decode bridging `VideoFrame`.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use foundation::native::{NativeError, NativeLib, NativeLocator};

use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

pub const MIN_AVUTIL_MAJOR: u32 = 61;
pub const MIN_AVCODEC_MAJOR: u32 = 63;
pub const MIN_AVFORMAT_MAJOR: u32 = 63;
pub const MIN_SWSCALE_MAJOR: u32 = 10;
pub const MIN_SWRESAMPLE_MAJOR: u32 = 7;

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
        min_major: u32,
    },
    InvalidInput(String),
    LimitsExceeded(String),
    FfmpegCall {
        op: &'static str,
        code: i32,
        detail: String,
    },
}

impl fmt::Display for FfmpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locator(msg) => write!(f, "FFmpeg native locator error: {msg}"),
            Self::MissingDirectory { path, reason } => {
                write!(f, "FFmpeg native directory missing/invalid at {}: {reason}", path.display())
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
                min_major,
            } => write!(
                f,
                "unsupported {library} version {actual} (expected major >= {min_major})"
            ),
            Self::InvalidInput(msg) => write!(f, "FFmpeg invalid input: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "FFmpeg DecodeLimits exceeded: {msg}"),
            Self::FfmpegCall { op, code, detail } => {
                write!(f, "FFmpeg call `{op}` failed ({code}): {detail}")
            }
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

// ============================================================================
// Platform dynamic-loader shim (Windows LoadLibraryExW / Unix dlopen)
// ============================================================================

#[cfg(windows)]
mod dynload {
    use super::*;

    type HModule = *mut c_void;
    type FarProc = *const c_void;

    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;
    const ERROR_INVALID_PARAMETER: u32 = 87;

    unsafe extern "system" {
        fn LoadLibraryExW(lpLibFileName: *const u16, hFile: *mut c_void, dwFlags: u32) -> HModule;
        fn LoadLibraryW(lpLibFileName: *const u16) -> HModule;
        fn GetProcAddress(hModule: HModule, lpProcName: *const c_char) -> FarProc;
        fn FreeLibrary(hLibModule: HModule) -> i32;
        fn GetLastError() -> u32;
    }

    pub struct SharedLibrary {
        handle: HModule,
        pub name: &'static str,
    }

    // SAFETY: Windows HMODULE handles are process-global module references safe to share across threads.
    unsafe impl Send for SharedLibrary {}
    // SAFETY: Windows HMODULE handles are immutable read-only code/data mappings once loaded.
    unsafe impl Sync for SharedLibrary {}

    impl SharedLibrary {
        pub fn open(lib_name: &'static str, path: &Path) -> Result<Self, FfmpegError> {
            use std::os::windows::ffi::OsStrExt;
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.is_empty() || wide.contains(&0) {
                return Err(FfmpegError::LibraryLoad {
                    library: lib_name.to_string(),
                    path: path.to_path_buf(),
                    detail: "invalid UTF-16 DLL path".to_string(),
                });
            }
            wide.push(0);

            let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
            // SAFETY: `wide` is NUL-terminated UTF-16 pointing to a verified file path; `hFile` must be null.
            let mut handle = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), flags) };
            let mut err = if handle.is_null() {
                // SAFETY: Reading thread-local Win32 last-error code after failed LoadLibraryExW.
                unsafe { GetLastError() }
            } else {
                0
            };

            if handle.is_null() && err == ERROR_INVALID_PARAMETER {
                // SAFETY: Fallback when path format rejects LoadLibraryExW search flags.
                handle = unsafe { LoadLibraryW(wide.as_ptr()) };
                if handle.is_null() {
                    // SAFETY: Reading thread-local Win32 last-error code.
                    err = unsafe { GetLastError() };
                }
            }

            if handle.is_null() {
                return Err(FfmpegError::LibraryLoad {
                    library: lib_name.to_string(),
                    path: path.to_path_buf(),
                    detail: format!("LoadLibraryExW failed with Win32 error {err}"),
                });
            }

            Ok(Self {
                handle,
                name: lib_name,
            })
        }

        pub unsafe fn symbol<T: Copy>(&self, sym_name: &'static str) -> Result<T, FfmpegError> {
            if std::mem::size_of::<T>() != std::mem::size_of::<FarProc>() {
                return Err(FfmpegError::MissingSymbol {
                    library: self.name.to_string(),
                    symbol: sym_name,
                });
            }
            let c_sym = CString::new(sym_name).map_err(|_| FfmpegError::MissingSymbol {
                library: self.name.to_string(),
                symbol: sym_name,
            })?;
            // SAFETY: `self.handle` is a valid loaded HMODULE and `c_sym` is NUL-terminated ASCII.
            let proc_addr = unsafe { GetProcAddress(self.handle, c_sym.as_ptr()) };
            if proc_addr.is_null() {
                return Err(FfmpegError::MissingSymbol {
                    library: self.name.to_string(),
                    symbol: sym_name,
                });
            }
            // SAFETY: Caller guarantees `T` is an `extern "C" fn` pointer matching the FFmpeg symbol.
            Ok(unsafe { std::mem::transmute_copy::<FarProc, T>(&proc_addr) })
        }
    }

    impl Drop for SharedLibrary {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` was returned by LoadLibraryExW/LoadLibraryW and is owned by `self`.
                unsafe {
                    let _ = FreeLibrary(self.handle);
                }
                self.handle = null_mut();
            }
        }
    }
}

#[cfg(unix)]
mod dynload {
    use super::*;

    const RTLD_NOW: c_int = 2;
    const RTLD_LOCAL: c_int = 0;

    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *const c_char;
    }

    pub struct SharedLibrary {
        handle: *mut c_void,
        pub name: &'static str,
    }

    // SAFETY: POSIX dlopen handles are process-wide module handles safe across threads.
    unsafe impl Send for SharedLibrary {}
    // SAFETY: Loaded shared object text/rodata segments are immutable across threads.
    unsafe impl Sync for SharedLibrary {}

    impl SharedLibrary {
        pub fn open(lib_name: &'static str, path: &Path) -> Result<Self, FfmpegError> {
            use std::os::unix::ffi::OsStrExt;
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| FfmpegError::LibraryLoad {
                library: lib_name.to_string(),
                path: path.to_path_buf(),
                detail: "path contains interior NUL".to_string(),
            })?;
            // SAFETY: `c_path` is a NUL-terminated filesystem path.
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            if handle.is_null() {
                // SAFETY: `dlerror()` returns static/thread-local NUL-terminated error string or null.
                let err_ptr = unsafe { dlerror() };
                let detail = if err_ptr.is_null() {
                    "dlopen returned null".to_string()
                } else {
                    // SAFETY: Non-null `dlerror()` pointer is valid NUL-terminated C string.
                    unsafe { CStr::from_ptr(err_ptr) }
                        .to_string_lossy()
                        .into_owned()
                };
                return Err(FfmpegError::LibraryLoad {
                    library: lib_name.to_string(),
                    path: path.to_path_buf(),
                    detail,
                });
            }
            Ok(Self {
                handle,
                name: lib_name,
            })
        }

        pub unsafe fn symbol<T: Copy>(&self, sym_name: &'static str) -> Result<T, FfmpegError> {
            if std::mem::size_of::<T>() != std::mem::size_of::<*mut c_void>() {
                return Err(FfmpegError::MissingSymbol {
                    library: self.name.to_string(),
                    symbol: sym_name,
                });
            }
            let c_sym = CString::new(sym_name).map_err(|_| FfmpegError::MissingSymbol {
                library: self.name.to_string(),
                symbol: sym_name,
            })?;
            // SAFETY: `self.handle` is a valid dlopen handle and `c_sym` is NUL-terminated.
            let addr = unsafe { dlsym(self.handle, c_sym.as_ptr()) };
            if addr.is_null() {
                return Err(FfmpegError::MissingSymbol {
                    library: self.name.to_string(),
                    symbol: sym_name,
                });
            }
            // SAFETY: Caller guarantees `T` is an `extern "C" fn` pointer matching the FFmpeg symbol.
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&addr) })
        }
    }

    impl Drop for SharedLibrary {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `self.handle` was returned by dlopen and is owned by `self`.
                unsafe {
                    let _ = dlclose(self.handle);
                }
                self.handle = null_mut();
            }
        }
    }
}

// ============================================================================
// Exact FFmpeg 9.1 C-ABI definitions & verified 64-bit struct field offsets
// Verified directly against shared/native/ffmpeg-lgpl-9.1/include/libav*/*.h
// ============================================================================

mod ffi {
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

    /// `libavutil/rational.h:58` (`sizeof(AVRational) == 8`)
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AVRational {
        pub num: c_int,
        pub den: c_int,
    }

    // `libavutil/pixfmt.h:73`
    pub const AV_PIX_FMT_YUV420P: c_int = 0;
    // `libavutil/avutil.h:200`
    pub const AVMEDIA_TYPE_VIDEO: c_int = 0;
    // `libavformat/avio.h:631`
    pub const AVIO_FLAG_WRITE: c_int = 2;
    // `libavformat/avformat.h:490, 499`
    pub const AVFMT_NOFILE: c_int = 0x0001;
    pub const AVFMT_GLOBALHEADER: c_int = 0x0040;
    // `libavcodec/avcodec.h:318`
    pub const AV_CODEC_FLAG_GLOBAL_HEADER: c_int = 1 << 22;
    // `libavutil/avutil.h:247`
    pub const AV_NOPTS_VALUE: i64 = i64::MIN;
    // `libavutil/error.h:57` (-MKTAG('E','O','F',' '))
    pub const AVERROR_EOF: c_int = -541_478_725;
    // `libavutil/error.h:41` (-EAGAIN)
    #[cfg(target_os = "macos")]
    pub const AVERROR_EAGAIN: c_int = -35;
    #[cfg(not(target_os = "macos"))]
    pub const AVERROR_EAGAIN: c_int = -11;

    // Verified 64-bit offsets from shared/native/ffmpeg-lgpl-9.1/include/:
    // libavutil/frame.h:479 (AVFrame)
    pub const AVFRAME_DATA_OFFSET: usize = 0;
    pub const AVFRAME_LINESIZE_OFFSET: usize = 64;
    pub const AVFRAME_WIDTH_OFFSET: usize = 104;
    pub const AVFRAME_HEIGHT_OFFSET: usize = 108;
    pub const AVFRAME_FORMAT_OFFSET: usize = 116;
    pub const AVFRAME_PTS_OFFSET: usize = 136;

    // libavcodec/packet.h:587 (AVPacket)
    pub const AVPACKET_STREAM_INDEX_OFFSET: usize = 36;

    // libavcodec/avcodec.h:443 (AVCodecContext)
    pub const AVCODECCTX_FLAGS_OFFSET: usize = 64;
    pub const AVCODECCTX_TIME_BASE_OFFSET: usize = 84;
    pub const AVCODECCTX_FRAMERATE_OFFSET: usize = 100;
    pub const AVCODECCTX_WIDTH_OFFSET: usize = 112;
    pub const AVCODECCTX_HEIGHT_OFFSET: usize = 116;
    pub const AVCODECCTX_PIX_FMT_OFFSET: usize = 136;
    pub const AVCODECCTX_GOP_SIZE_OFFSET: usize = 332;

    // libavcodec/codec_par.h:49 (AVCodecParameters)
    pub const AVCODECPAR_CODEC_ID_OFFSET: usize = 4;
    pub const AVCODECPAR_WIDTH_OFFSET: usize = 72;
    pub const AVCODECPAR_HEIGHT_OFFSET: usize = 76;

    // libavformat/avformat.h:528 (AVOutputFormat)
    pub const AVOUTPUTFORMAT_FLAGS_OFFSET: usize = 44;

    // libavformat/avformat.h:770 (AVStream)
    pub const AVSTREAM_INDEX_OFFSET: usize = 8;
    pub const AVSTREAM_CODECPAR_OFFSET: usize = 16;
    pub const AVSTREAM_TIME_BASE_OFFSET: usize = 32;
    pub const AVSTREAM_AVG_FRAME_RATE_OFFSET: usize = 88;

    // libavformat/avformat.h:1403 (AVFormatContext)
    pub const AVFORMATCTX_OFORMAT_OFFSET: usize = 16;
    pub const AVFORMATCTX_PB_OFFSET: usize = 32;
    pub const AVFORMATCTX_NB_STREAMS_OFFSET: usize = 44;
    pub const AVFORMATCTX_STREAMS_OFFSET: usize = 48;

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

struct FfmpegApi {
    // avutil-61
    avutil_version: unsafe extern "C" fn() -> c_uint,
    avutil_configuration: unsafe extern "C" fn() -> *const c_char,
    avutil_license: unsafe extern "C" fn() -> *const c_char,
    av_strerror: unsafe extern "C" fn(errnum: c_int, errbuf: *mut c_char, errbuf_size: usize) -> c_int,
    av_opt_set: unsafe extern "C" fn(
        obj: *mut c_void,
        name: *const c_char,
        val: *const c_char,
        search_flags: c_int,
    ) -> c_int,
    av_frame_alloc: unsafe extern "C" fn() -> *mut ffi::AVFrame,
    av_frame_get_buffer: unsafe extern "C" fn(frame: *mut ffi::AVFrame, align: c_int) -> c_int,
    av_frame_make_writable: unsafe extern "C" fn(frame: *mut ffi::AVFrame) -> c_int,
    av_frame_unref: unsafe extern "C" fn(frame: *mut ffi::AVFrame),
    av_frame_free: unsafe extern "C" fn(frame: *mut *mut ffi::AVFrame),

    // swresample-7 / swscale-10
    swresample_version: unsafe extern "C" fn() -> c_uint,
    swscale_version: unsafe extern "C" fn() -> c_uint,

    // avcodec-63
    avcodec_version: unsafe extern "C" fn() -> c_uint,
    avcodec_configuration: unsafe extern "C" fn() -> *const c_char,
    avcodec_find_encoder_by_name: unsafe extern "C" fn(name: *const c_char) -> *const ffi::AVCodec,
    avcodec_find_decoder: unsafe extern "C" fn(id: c_int) -> *const ffi::AVCodec,
    avcodec_alloc_context3: unsafe extern "C" fn(codec: *const ffi::AVCodec) -> *mut ffi::AVCodecContext,
    avcodec_open2: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        codec: *const ffi::AVCodec,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    avcodec_free_context: unsafe extern "C" fn(avctx: *mut *mut ffi::AVCodecContext),
    avcodec_parameters_from_context: unsafe extern "C" fn(
        par: *mut ffi::AVCodecParameters,
        codec: *const ffi::AVCodecContext,
    ) -> c_int,
    avcodec_parameters_to_context: unsafe extern "C" fn(
        codec: *mut ffi::AVCodecContext,
        par: *const ffi::AVCodecParameters,
    ) -> c_int,
    avcodec_send_frame: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        frame: *const ffi::AVFrame,
    ) -> c_int,
    avcodec_receive_packet: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        avpkt: *mut ffi::AVPacket,
    ) -> c_int,
    avcodec_send_packet: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        avpkt: *const ffi::AVPacket,
    ) -> c_int,
    avcodec_receive_frame: unsafe extern "C" fn(
        avctx: *mut ffi::AVCodecContext,
        frame: *mut ffi::AVFrame,
    ) -> c_int,
    av_packet_alloc: unsafe extern "C" fn() -> *mut ffi::AVPacket,
    av_packet_unref: unsafe extern "C" fn(pkt: *mut ffi::AVPacket),
    av_packet_free: unsafe extern "C" fn(pkt: *mut *mut ffi::AVPacket),
    av_packet_rescale_ts: unsafe extern "C" fn(
        pkt: *mut ffi::AVPacket,
        tb_src: ffi::AVRational,
        tb_dst: ffi::AVRational,
    ),

    // avformat-63
    avformat_version: unsafe extern "C" fn() -> c_uint,
    avformat_configuration: unsafe extern "C" fn() -> *const c_char,
    avformat_alloc_output_context2: unsafe extern "C" fn(
        ctx: *mut *mut ffi::AVFormatContext,
        oformat: *const ffi::AVOutputFormat,
        format_name: *const c_char,
        filename: *const c_char,
    ) -> c_int,
    avformat_new_stream: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        c: *const ffi::AVCodec,
    ) -> *mut ffi::AVStream,
    avio_open: unsafe extern "C" fn(
        s: *mut *mut ffi::AVIOContext,
        url: *const c_char,
        flags: c_int,
    ) -> c_int,
    avio_closep: unsafe extern "C" fn(s: *mut *mut ffi::AVIOContext) -> c_int,
    avformat_write_header: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    av_interleaved_write_frame: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        pkt: *mut ffi::AVPacket,
    ) -> c_int,
    av_write_trailer: unsafe extern "C" fn(s: *mut ffi::AVFormatContext) -> c_int,
    avformat_open_input: unsafe extern "C" fn(
        ps: *mut *mut ffi::AVFormatContext,
        url: *const c_char,
        fmt: *const ffi::AVInputFormat,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    avformat_find_stream_info: unsafe extern "C" fn(
        ic: *mut ffi::AVFormatContext,
        options: *mut *mut ffi::AVDictionary,
    ) -> c_int,
    av_find_best_stream: unsafe extern "C" fn(
        ic: *mut ffi::AVFormatContext,
        media_type: c_int,
        wanted_stream_nb: c_int,
        related_stream: c_int,
        decoder_ret: *mut *const ffi::AVCodec,
        flags: c_int,
    ) -> c_int,
    av_read_frame: unsafe extern "C" fn(
        s: *mut ffi::AVFormatContext,
        pkt: *mut ffi::AVPacket,
    ) -> c_int,
    avformat_close_input: unsafe extern "C" fn(s: *mut *mut ffi::AVFormatContext),
    avformat_free_context: unsafe extern "C" fn(s: *mut ffi::AVFormatContext),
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

fn resolve_ffmpeg_root_dir() -> Result<PathBuf, FfmpegError> {
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(manifest_dir);
        if p.is_dir() {
            match NativeLocator::discover(p) {
                Ok(loc) => return Ok(loc.resolve(NativeLib::Ffmpeg)?),
                Err(NativeError::ConfigNotFound { .. }) => {}
                Err(other) => return Err(other.into()),
            }
        }
    }

    let cwd = std::env::current_dir().map_err(|e| FfmpegError::Locator(e.to_string()))?;
    match NativeLocator::discover(&cwd) {
        Ok(loc) => Ok(loc.resolve(NativeLib::Ffmpeg)?),
        Err(NativeError::ConfigNotFound { .. }) => {
            if let Ok(exe) = std::env::current_exe()
                && let Some(parent) = exe.parent()
            {
                let loc = NativeLocator::discover(parent)?;
                return Ok(loc.resolve(NativeLib::Ffmpeg)?);
            }
            Err(FfmpegError::Locator(
                "could not discover broadsword.toml from manifest dir, cwd, or executable dir".into(),
            ))
        }
        Err(other) => Err(other.into()),
    }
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
        ("avutil", avutil_ver, MIN_AVUTIL_MAJOR),
        ("avcodec", avcodec_ver, MIN_AVCODEC_MAJOR),
        ("avformat", avformat_ver, MIN_AVFORMAT_MAJOR),
        ("swscale", swscale_ver, MIN_SWSCALE_MAJOR),
        ("swresample", swresample_ver, MIN_SWRESAMPLE_MAJOR),
    ];
    for (name, actual, min_major) in checks {
        if actual.major < min_major {
            return Err(FfmpegError::UnsupportedVersion {
                library: name,
                actual,
                min_major,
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

    /// Loads FFmpeg shared libraries directly from `<root_dir>/bin/` in topological dependency order.
    pub fn load_from_dir(root_dir: &Path) -> Result<Self, FfmpegError> {
        if root_dir.as_os_str().is_empty() || !root_dir.is_dir() {
            return Err(FfmpegError::MissingDirectory {
                path: root_dir.to_path_buf(),
                reason: "directory does not exist".to_string(),
            });
        }
        let bin_dir = if root_dir.join("bin").is_dir() {
            root_dir.join("bin")
        } else {
            return Err(FfmpegError::MissingDirectory {
                path: root_dir.to_path_buf(),
                reason: "missing `bin` subdirectory".to_string(),
            });
        };

        let mut paths = Vec::with_capacity(LIB_FILENAMES.len());
        for fname in LIB_FILENAMES {
            let dll_path = bin_dir.join(fname);
            if !dll_path.is_file() {
                return Err(FfmpegError::MissingDirectory {
                    path: dll_path,
                    reason: format!("missing required FFmpeg library `{fname}`"),
                });
            }
            paths.push(dll_path);
        }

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
                av_strerror: avutil.symbol("av_strerror")?,
                av_opt_set: avutil.symbol("av_opt_set")?,
                av_frame_alloc: avutil.symbol("av_frame_alloc")?,
                av_frame_get_buffer: avutil.symbol("av_frame_get_buffer")?,
                av_frame_make_writable: avutil.symbol("av_frame_make_writable")?,
                av_frame_unref: avutil.symbol("av_frame_unref")?,
                av_frame_free: avutil.symbol("av_frame_free")?,

                swresample_version: swresample.symbol("swresample_version")?,
                swscale_version: swscale.symbol("swscale_version")?,

                avcodec_version: avcodec.symbol("avcodec_version")?,
                avcodec_configuration: avcodec.symbol("avcodec_configuration")?,
                avcodec_find_encoder_by_name: avcodec.symbol("avcodec_find_encoder_by_name")?,
                avcodec_find_decoder: avcodec.symbol("avcodec_find_decoder")?,
                avcodec_alloc_context3: avcodec.symbol("avcodec_alloc_context3")?,
                avcodec_open2: avcodec.symbol("avcodec_open2")?,
                avcodec_free_context: avcodec.symbol("avcodec_free_context")?,
                avcodec_parameters_from_context: avcodec.symbol("avcodec_parameters_from_context")?,
                avcodec_parameters_to_context: avcodec.symbol("avcodec_parameters_to_context")?,
                avcodec_send_frame: avcodec.symbol("avcodec_send_frame")?,
                avcodec_receive_packet: avcodec.symbol("avcodec_receive_packet")?,
                avcodec_send_packet: avcodec.symbol("avcodec_send_packet")?,
                avcodec_receive_frame: avcodec.symbol("avcodec_receive_frame")?,
                av_packet_alloc: avcodec.symbol("av_packet_alloc")?,
                av_packet_unref: avcodec.symbol("av_packet_unref")?,
                av_packet_free: avcodec.symbol("av_packet_free")?,
                av_packet_rescale_ts: avcodec.symbol("av_packet_rescale_ts")?,

                avformat_version: avformat.symbol("avformat_version")?,
                avformat_configuration: avformat.symbol("avformat_configuration")?,
                avformat_alloc_output_context2: avformat.symbol("avformat_alloc_output_context2")?,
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
                avformat_close_input: avformat.symbol("avformat_close_input")?,
                avformat_free_context: avformat.symbol("avformat_free_context")?,
            }
        };

        // SAFETY: All version/configuration/license functions take zero arguments and return constants/static strings.
        let (avutil_ver, avcodec_ver, avformat_ver, swscale_ver, swresample_ver, avutil_cfg, avcodec_cfg, avformat_cfg, license) = unsafe {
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

    /// Queries whether an LGPL-allowed encoder exists in the loaded `avcodec` library.
    pub fn has_encoder(&self, name: &str) -> Result<bool, FfmpegError> {
        if GPL_FORBIDDEN_ENCODERS.iter().any(|&g| g.eq_ignore_ascii_case(name)) {
            return Ok(false);
        }
        let c_name = CString::new(name)
            .map_err(|_| FfmpegError::InvalidInput("encoder name contains interior NUL".into()))?;
        // SAFETY: `c_name` is NUL-terminated; `avcodec_find_encoder_by_name` returns static pointer or null.
        let enc = unsafe { (self.api.avcodec_find_encoder_by_name)(c_name.as_ptr()) };
        Ok(!enc.is_null())
    }

    fn strerror(&self, code: c_int) -> String {
        let mut buf = [0_u8; 128];
        // SAFETY: `buf` is 128 writable bytes and `av_strerror` always NUL-terminates when size > 0.
        let rc = unsafe {
            (self.api.av_strerror)(code, buf.as_mut_ptr().cast::<c_char>(), buf.len())
        };
        if rc < 0 {
            return format!("AVERROR({code})");
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    fn check_rc(&self, op: &'static str, rc: c_int) -> Result<(), FfmpegError> {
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
            return Err(FfmpegError::InvalidInput("frames slice must not be empty".into()));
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
        let c_fmt = match &config.container_format {
            Some(fmt_name) => Some(
                CString::new(fmt_name.as_str())
                    .map_err(|_| FfmpegError::InvalidInput("container_format contains NUL".into()))?,
            ),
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
            ffi::write_at::<c_int>(base, ffi::AVCODECCTX_PIX_FMT_OFFSET, ffi::AV_PIX_FMT_YUV420P);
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
        let par_rc = unsafe {
            (self.api.avcodec_parameters_from_context)(stream_codecpar, enc_guard.ptr)
        };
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
                return Err(FfmpegError::InvalidInput("stream index out of range".into()));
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
                return Err(FfmpegError::InvalidInput("null AVCodecParameters pointer".into()));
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
        let to_ctx_rc = unsafe { (self.api.avcodec_parameters_to_context)(dec_guard.ptr, codecpar) };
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
                ffi::read_at(pkt_guard.ptr.cast::<u8>(), ffi::AVPACKET_STREAM_INDEX_OFFSET)
            };
            if pkt_stream == stream_idx {
                // SAFETY: Sends packet to opened decoder.
                let send_rc =
                    unsafe { (self.api.avcodec_send_packet)(dec_guard.ptr, pkt_guard.ptr) };
                // SAFETY: Always unref packet after `avcodec_send_packet`.
                unsafe { (self.api.av_packet_unref)(pkt_guard.ptr) };
                self.check_rc("avcodec_send_packet", send_rc)?;
                self.drain_decoded_frames(
                    dec_guard.ptr,
                    frame_guard.ptr,
                    limits,
                    &mut out_frames,
                )?;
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
        return Err(FfmpegError::InvalidInput("decoded AVFrame plane pointer is null".into()));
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
