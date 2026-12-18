//! `Nvdec` hardware video decode backend (CODEC-design.md §3.2, WP-3).
//!
//! Linux-only: loads the NVIDIA driver's `libcuda.so.1` and `libnvcuvid.so.1` exclusively through
//! [`foundation::dynlib::DynLib::open_system_library`] (both already in WP-2's
//! `ALLOWED_UNIX_SYSTEM_LIBS`), with minimal hand-written `#[repr(C)]` declarations of the CUDA
//! driver API and NVIDIA Video Codec SDK `nvcuvid.h` / `cuviddec.h` ABI (zero new Cargo deps).
//!
//! - **Probe (never `dlopen`-only):** `cuInit(0)` → `cuDeviceGetCount > 0` → device 0 primary CUDA
//!   context → `cuvidGetDecoderCaps` per codec (H.264, HEVC, VP9, AV1; 8-bit 4:2:0). Reports
//!   `Available { hw: true }`, `MissingLibrary`, `NoHardware`, or `UnsupportedProfile` honestly.
//! - **Pipeline:** `DecodeLimits` + `cuvidGetDecoderCaps` min/max validation →
//!   `cuvidCreateVideoParser` / `cuvidParseVideoData` → `cuvidCreateDecoder` (from the parser's
//!   sequence callback) → `cuvidDecodePicture` → `cuvidMapVideoFrame64` → `cuMemcpyDtoH_v2`
//!   (NV12 → planar YUV420p into the caller's reusable [`VideoFrame`]).
//!
//! The vendor driver covers the hardware decoder's patent licenses; no FFmpeg code is involved.
//! On non-Linux targets the backend is registered but reports `MissingLibrary` (Windows uses
//! Media Foundation per CODEC-design.md §2.4).

use crate::codec::backends::BackendEntry;
use crate::codec::types::{
    AudioCodec, BackendProbe, BackendStatus, CodecBackendId, CodecDirection, CodecError,
    CodecPolicy, VideoCodec, VideoDecoder, VideoStreamConfig,
};

pub(crate) const BACKEND_ENTRY: BackendEntry = BackendEntry {
    id: CodecBackendId::Nvdec,
    name: "nvdec",
    probe_video,
    probe_audio,
    create_video_decoder: Some(create_video_decoder),
    create_audio_decoder: None,
    create_video_encoder: None,
    create_audio_encoder: None,
};

/// Codecs NVDEC is wired for in this backend (CODEC-design.md §3.2).
const fn nvdec_supports(codec: VideoCodec) -> bool {
    matches!(
        codec,
        VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Vp9 | VideoCodec::Av1
    )
}

fn probe_audio(
    codec: AudioCodec,
    _direction: CodecDirection,
    _policy: CodecPolicy,
) -> BackendProbe {
    BackendProbe::unavailable(
        BackendStatus::UnsupportedProfile,
        format!("NVDEC is a video-only decoder; `{codec}` audio is not supported"),
    )
}

fn probe_video(codec: VideoCodec, direction: CodecDirection, _policy: CodecPolicy) -> BackendProbe {
    if direction != CodecDirection::Decode {
        return BackendProbe::unavailable(
            BackendStatus::UnsupportedProfile,
            "NVDEC is decode-only",
        );
    }
    if !nvdec_supports(codec) {
        return BackendProbe::unavailable(
            BackendStatus::UnsupportedProfile,
            format!("`{codec}` is not decoded by the NVDEC backend"),
        );
    }
    platform::probe(codec)
}

fn create_video_decoder(
    config: &VideoStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn VideoDecoder>, CodecError> {
    if !nvdec_supports(config.codec) {
        return Err(CodecError::UnsupportedProfile(format!(
            "`{}` is not decoded by the NVDEC backend",
            config.codec
        )));
    }
    if config.width > 0 && config.height > 0 {
        config
            .limits
            .check_dimensions(config.width, config.height, 4)
            .map_err(CodecError::LimitsExceeded)?;
    }
    platform::create(config)
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use crate::codec::types::{
        BackendProbe, BackendStatus, CodecBackendId, CodecError, VideoCodec, VideoDecoder,
        VideoStreamConfig,
    };

    const DETAIL: &str = "the NVDEC backend is implemented for Linux only in this build";

    pub(super) fn probe(_codec: VideoCodec) -> BackendProbe {
        BackendProbe::unavailable(BackendStatus::MissingLibrary, DETAIL)
    }

    pub(super) fn create(_config: &VideoStreamConfig) -> Result<Box<dyn VideoDecoder>, CodecError> {
        Err(CodecError::BackendFailed {
            backend: CodecBackendId::Nvdec,
            detail: DETAIL.into(),
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
    use std::mem::{offset_of, size_of};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use foundation::dynlib::DynLib;

    use crate::codec::types::{
        BackendProbe, BackendStatus, CodecBackendId, CodecError, EncodedPacket, VideoCodec,
        VideoDecoder, VideoStreamConfig,
    };
    use crate::limits::DecodeLimits;
    use crate::video::VideoFrame;

    // ---------------------------------------------------------------------------------------
    // CUDA driver API + NVIDIA Video Codec SDK (`cuviddec.h`, `nvcuvid.h`) ABI declarations
    // ---------------------------------------------------------------------------------------

    type CuResult = c_int;
    type CuDevice = c_int;
    type CuContext = *mut c_void;
    type CuDevicePtr = u64;
    type CuVideoParser = *mut c_void;
    type CuVideoDecoder = *mut c_void;
    type CuVideoCtxLock = *mut c_void;

    const CUDA_SUCCESS: CuResult = 0;

    const CUDA_VIDEO_CODEC_H264: c_int = 4;
    const CUDA_VIDEO_CODEC_HEVC: c_int = 8;
    const CUDA_VIDEO_CODEC_VP9: c_int = 10;
    const CUDA_VIDEO_CODEC_AV1: c_int = 11;

    const CUDA_VIDEO_CHROMA_420: c_int = 1;
    const CUDA_VIDEO_SURFACE_NV12: c_int = 0;
    const CUDA_VIDEO_DEINTERLACE_WEAVE: c_int = 0;
    const CUDA_VIDEO_DEINTERLACE_ADAPTIVE: c_int = 2;
    const CUDA_VIDEO_CREATE_PREFER_CUVID: c_ulong = 0x04;

    const CUVID_PKT_ENDOFSTREAM: c_ulong = 0x01;
    const CUVID_PKT_TIMESTAMP: c_ulong = 0x02;

    const CUVID_DECODE_STATUS_ERROR: c_int = 8;

    /// `CUVIDDECODECAPS`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidDecodeCaps {
        codec_type: c_int,
        chroma_format: c_int,
        bit_depth_minus8: c_uint,
        reserved1: [c_uint; 3],
        is_supported: u8,
        num_nvdecs: u8,
        output_format_mask: u16,
        max_width: c_uint,
        max_height: c_uint,
        max_mb_count: c_uint,
        min_width: u16,
        min_height: u16,
        is_histogram_supported: u8,
        counter_bit_depth: u8,
        max_histogram_bins: u16,
        reserved3: [c_uint; 10],
    }

    /// `short left, top, right, bottom` rectangles inside `CUVIDDECODECREATEINFO`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect16 {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    /// `CUVIDDECODECREATEINFO`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidDecodeCreateInfo {
        width: c_ulong,
        height: c_ulong,
        num_decode_surfaces: c_ulong,
        codec_type: c_int,
        chroma_format: c_int,
        creation_flags: c_ulong,
        bit_depth_minus8: c_ulong,
        intra_decode_only: c_ulong,
        max_width: c_ulong,
        max_height: c_ulong,
        reserved1: c_ulong,
        display_area: Rect16,
        output_format: c_int,
        deinterlace_mode: c_int,
        target_width: c_ulong,
        target_height: c_ulong,
        num_output_surfaces: c_ulong,
        vid_lock: CuVideoCtxLock,
        target_rect: Rect16,
        enable_histogram: c_ulong,
        reserved2: [c_ulong; 4],
    }

    /// `CUVIDEOFORMAT` (only read through the sequence-callback pointer).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvideoFormat {
        codec: c_int,
        frame_rate_num: c_uint,
        frame_rate_den: c_uint,
        progressive_sequence: u8,
        bit_depth_luma_minus8: u8,
        bit_depth_chroma_minus8: u8,
        min_num_decode_surfaces: u8,
        coded_width: c_uint,
        coded_height: c_uint,
        display_left: c_int,
        display_top: c_int,
        display_right: c_int,
        display_bottom: c_int,
        chroma_format: c_int,
        bitrate: c_uint,
        display_aspect_x: c_int,
        display_aspect_y: c_int,
        video_signal_description: [u8; 4],
        seqhdr_data_length: c_uint,
    }

    /// `CUVIDPARSERDISPINFO`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidParserDispInfo {
        picture_index: c_int,
        progressive_frame: c_int,
        top_field_first: c_int,
        repeat_first_field: c_int,
        timestamp: i64,
    }

    /// `CUVIDPROCPARAMS`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidProcParams {
        progressive_frame: c_int,
        second_field: c_int,
        top_field_first: c_int,
        unpaired_field: c_int,
        reserved_flags: c_uint,
        reserved_zero: c_uint,
        raw_input_dptr: u64,
        raw_input_pitch: c_uint,
        raw_input_format: c_uint,
        raw_output_dptr: u64,
        raw_output_pitch: c_uint,
        reserved1: c_uint,
        output_stream: *mut c_void,
        reserved: [c_uint; 46],
        histogram_dptr: *mut u64,
        reserved2: [*mut c_void; 1],
    }

    /// `CUVIDSOURCEDATAPACKET`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidSourceDataPacket {
        flags: c_ulong,
        payload_size: c_ulong,
        payload: *const u8,
        timestamp: i64,
    }

    /// `CUVIDGETDECODESTATUS`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidGetDecodeStatus {
        decode_status: c_int,
        reserved: [c_uint; 31],
        reserved_ptr: [*mut c_void; 8],
    }

    type SequenceCallback = unsafe extern "C" fn(*mut c_void, *mut CuvideoFormat) -> c_int;
    /// Receives an opaque `CUVIDPICPARAMS *` forwarded verbatim to `cuvidDecodePicture`.
    type DecodeCallback = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
    type DisplayCallback = unsafe extern "C" fn(*mut c_void, *mut CuvidParserDispInfo) -> c_int;

    /// `CUVIDPARSERPARAMS`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidParserParams {
        codec_type: c_int,
        max_num_decode_surfaces: c_uint,
        clock_rate: c_uint,
        error_threshold: c_uint,
        max_display_delay: c_uint,
        /// `bAnnexb : 1` + `uReserved : 31` bitfield.
        annexb_bits: c_uint,
        reserved1: [c_uint; 4],
        user_data: *mut c_void,
        sequence_callback: Option<SequenceCallback>,
        decode_picture: Option<DecodeCallback>,
        display_picture: Option<DisplayCallback>,
        get_operating_point: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
        get_sei_msg: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
        reserved2: [*mut c_void; 5],
        ext_video_info: *mut c_void,
    }

    // Layouts verified against NVIDIA Video Codec SDK 12.x headers on LP64 Linux.
    const _: () = {
        assert!(size_of::<CuvidDecodeCaps>() == 88);
        assert!(offset_of!(CuvidDecodeCaps, is_supported) == 24);
        assert!(offset_of!(CuvidDecodeCaps, max_width) == 28);
        assert!(offset_of!(CuvidDecodeCaps, max_mb_count) == 36);
        assert!(offset_of!(CuvidDecodeCaps, min_width) == 40);
        assert!(offset_of!(CuvidDecodeCaps, min_height) == 42);

        assert!(size_of::<CuvidDecodeCreateInfo>() == 176);
        assert!(offset_of!(CuvidDecodeCreateInfo, codec_type) == 24);
        assert!(offset_of!(CuvidDecodeCreateInfo, creation_flags) == 32);
        assert!(offset_of!(CuvidDecodeCreateInfo, display_area) == 80);
        assert!(offset_of!(CuvidDecodeCreateInfo, output_format) == 88);
        assert!(offset_of!(CuvidDecodeCreateInfo, target_width) == 96);
        assert!(offset_of!(CuvidDecodeCreateInfo, vid_lock) == 120);
        assert!(offset_of!(CuvidDecodeCreateInfo, target_rect) == 128);
        assert!(offset_of!(CuvidDecodeCreateInfo, enable_histogram) == 136);

        assert!(size_of::<CuvideoFormat>() == 64);
        assert!(offset_of!(CuvideoFormat, min_num_decode_surfaces) == 15);
        assert!(offset_of!(CuvideoFormat, coded_width) == 16);
        assert!(offset_of!(CuvideoFormat, display_left) == 24);
        assert!(offset_of!(CuvideoFormat, chroma_format) == 40);
        assert!(offset_of!(CuvideoFormat, video_signal_description) == 56);

        assert!(size_of::<CuvidParserDispInfo>() == 24);
        assert!(offset_of!(CuvidParserDispInfo, timestamp) == 16);

        assert!(size_of::<CuvidProcParams>() == 264);
        assert!(offset_of!(CuvidProcParams, raw_input_dptr) == 24);
        assert!(offset_of!(CuvidProcParams, output_stream) == 56);
        assert!(offset_of!(CuvidProcParams, histogram_dptr) == 248);

        assert!(size_of::<CuvidSourceDataPacket>() == 32);
        assert!(offset_of!(CuvidSourceDataPacket, payload) == 16);

        assert!(size_of::<CuvidGetDecodeStatus>() == 192);

        assert!(size_of::<CuvidParserParams>() == 136);
        assert!(offset_of!(CuvidParserParams, annexb_bits) == 20);
        assert!(offset_of!(CuvidParserParams, user_data) == 40);
        assert!(offset_of!(CuvidParserParams, sequence_callback) == 48);
        assert!(offset_of!(CuvidParserParams, display_picture) == 64);
        assert!(offset_of!(CuvidParserParams, ext_video_info) == 128);
    };

    /// Byte offset of `int CurrPicIdx` inside `CUVIDPICPARAMS` (after `PicWidthInMbs`,
    /// `FrameHeightInMbs`).
    const PICPARAMS_CURR_PIC_IDX_OFFSET: usize = 8;

    struct CudaApi {
        init: unsafe extern "C" fn(c_uint) -> CuResult,
        device_get_count: unsafe extern "C" fn(*mut c_int) -> CuResult,
        device_get: unsafe extern "C" fn(*mut CuDevice, c_int) -> CuResult,
        driver_get_version: unsafe extern "C" fn(*mut c_int) -> CuResult,
        primary_ctx_retain: unsafe extern "C" fn(*mut CuContext, CuDevice) -> CuResult,
        primary_ctx_release: unsafe extern "C" fn(CuDevice) -> CuResult,
        ctx_push_current: unsafe extern "C" fn(CuContext) -> CuResult,
        ctx_pop_current: unsafe extern "C" fn(*mut CuContext) -> CuResult,
        memcpy_dtoh: unsafe extern "C" fn(*mut c_void, CuDevicePtr, usize) -> CuResult,
        get_error_name: Option<unsafe extern "C" fn(CuResult, *mut *const c_char) -> CuResult>,
    }

    struct CuvidApi {
        get_decoder_caps: unsafe extern "C" fn(*mut CuvidDecodeCaps) -> CuResult,
        create_decoder:
            unsafe extern "C" fn(*mut CuVideoDecoder, *mut CuvidDecodeCreateInfo) -> CuResult,
        destroy_decoder: unsafe extern "C" fn(CuVideoDecoder) -> CuResult,
        decode_picture: unsafe extern "C" fn(CuVideoDecoder, *mut c_void) -> CuResult,
        get_decode_status: Option<
            unsafe extern "C" fn(CuVideoDecoder, c_int, *mut CuvidGetDecodeStatus) -> CuResult,
        >,
        map_video_frame: unsafe extern "C" fn(
            CuVideoDecoder,
            c_int,
            *mut CuDevicePtr,
            *mut c_uint,
            *mut CuvidProcParams,
        ) -> CuResult,
        unmap_video_frame: unsafe extern "C" fn(CuVideoDecoder, CuDevicePtr) -> CuResult,
        create_video_parser:
            unsafe extern "C" fn(*mut CuVideoParser, *mut CuvidParserParams) -> CuResult,
        parse_video_data:
            unsafe extern "C" fn(CuVideoParser, *mut CuvidSourceDataPacket) -> CuResult,
        destroy_video_parser: unsafe extern "C" fn(CuVideoParser) -> CuResult,
        ctx_lock_create: unsafe extern "C" fn(*mut CuVideoCtxLock, CuContext) -> CuResult,
        ctx_lock_destroy: unsafe extern "C" fn(CuVideoCtxLock) -> CuResult,
    }

    /// Live `cuvidGetDecoderCaps` result for one codec (8-bit 4:2:0).
    #[derive(Debug, Clone, Copy)]
    struct CodecCaps {
        supported: bool,
        min_width: u32,
        min_height: u32,
        max_width: u32,
        max_height: u32,
        max_mb_count: u32,
    }

    /// Process-wide, lazily probed NVDEC runtime (libraries + device + capability table).
    struct Runtime {
        cuda: CudaApi,
        cuvid: CuvidApi,
        device: CuDevice,
        version: String,
        /// Caps in [`CAPS_CODECS`] order.
        caps: [CodecCaps; 4],
        _libs: [DynLib; 2],
    }

    const CAPS_CODECS: [VideoCodec; 4] = [
        VideoCodec::H264,
        VideoCodec::Hevc,
        VideoCodec::Vp9,
        VideoCodec::Av1,
    ];

    fn cuda_codec(codec: VideoCodec) -> Option<c_int> {
        match codec {
            VideoCodec::H264 => Some(CUDA_VIDEO_CODEC_H264),
            VideoCodec::Hevc => Some(CUDA_VIDEO_CODEC_HEVC),
            VideoCodec::Vp9 => Some(CUDA_VIDEO_CODEC_VP9),
            VideoCodec::Av1 => Some(CUDA_VIDEO_CODEC_AV1),
            VideoCodec::Vp8 | VideoCodec::Ffv1 | VideoCodec::Mjpeg => None,
        }
    }

    struct ProbeFailure {
        status: BackendStatus,
        detail: String,
    }

    static RUNTIME: OnceLock<Result<Runtime, ProbeFailure>> = OnceLock::new();

    fn runtime() -> Result<&'static Runtime, &'static ProbeFailure> {
        RUNTIME.get_or_init(Runtime::load).as_ref()
    }

    impl Runtime {
        fn error_name(&self, rc: CuResult) -> String {
            cuda_error_name(self.cuda.get_error_name, rc)
        }

        fn caps(&self, codec: VideoCodec) -> Option<CodecCaps> {
            CAPS_CODECS
                .iter()
                .position(|&c| c == codec)
                .map(|idx| self.caps[idx])
        }

        fn load() -> Result<Self, ProbeFailure> {
            let missing = |detail: String| ProbeFailure {
                status: BackendStatus::MissingLibrary,
                detail,
            };
            let cuda_lib = DynLib::open_system_library("libcuda.so.1").map_err(|e| {
                missing(format!(
                    "NVIDIA CUDA driver `libcuda.so.1` unavailable: {e}"
                ))
            })?;
            let cuvid_lib = DynLib::open_system_library("libnvcuvid.so.1").map_err(|e| {
                missing(format!(
                    "NVIDIA video decode driver `libnvcuvid.so.1` unavailable: {e}"
                ))
            })?;

            macro_rules! sym {
                ($lib:expr, $name:literal) => {
                    // SAFETY: Each requested type matches the documented C prototype of the
                    // named CUDA driver API / NVCUVID export on LP64 Linux.
                    unsafe { $lib.symbol_str($name) }.map_err(|e| {
                        missing(format!("missing NVDEC/CUDA symbol `{}`: {e}", $name))
                    })?
                };
            }
            macro_rules! opt_sym {
                ($lib:expr, $name:literal) => {
                    // SAFETY: Same prototype guarantee as `sym!`; absence is tolerated.
                    unsafe { $lib.symbol_str($name) }.ok()
                };
            }

            let cuda = CudaApi {
                init: sym!(cuda_lib, "cuInit"),
                device_get_count: sym!(cuda_lib, "cuDeviceGetCount"),
                device_get: sym!(cuda_lib, "cuDeviceGet"),
                driver_get_version: sym!(cuda_lib, "cuDriverGetVersion"),
                primary_ctx_retain: sym!(cuda_lib, "cuDevicePrimaryCtxRetain"),
                primary_ctx_release: sym!(cuda_lib, "cuDevicePrimaryCtxRelease_v2"),
                ctx_push_current: sym!(cuda_lib, "cuCtxPushCurrent_v2"),
                ctx_pop_current: sym!(cuda_lib, "cuCtxPopCurrent_v2"),
                memcpy_dtoh: sym!(cuda_lib, "cuMemcpyDtoH_v2"),
                get_error_name: opt_sym!(cuda_lib, "cuGetErrorName"),
            };
            let cuvid = CuvidApi {
                get_decoder_caps: sym!(cuvid_lib, "cuvidGetDecoderCaps"),
                create_decoder: sym!(cuvid_lib, "cuvidCreateDecoder"),
                destroy_decoder: sym!(cuvid_lib, "cuvidDestroyDecoder"),
                decode_picture: sym!(cuvid_lib, "cuvidDecodePicture"),
                get_decode_status: opt_sym!(cuvid_lib, "cuvidGetDecodeStatus"),
                map_video_frame: sym!(cuvid_lib, "cuvidMapVideoFrame64"),
                unmap_video_frame: sym!(cuvid_lib, "cuvidUnmapVideoFrame64"),
                create_video_parser: sym!(cuvid_lib, "cuvidCreateVideoParser"),
                parse_video_data: sym!(cuvid_lib, "cuvidParseVideoData"),
                destroy_video_parser: sym!(cuvid_lib, "cuvidDestroyVideoParser"),
                ctx_lock_create: sym!(cuvid_lib, "cuvidCtxLockCreate"),
                ctx_lock_destroy: sym!(cuvid_lib, "cuvidCtxLockDestroy"),
            };

            let no_hw = |detail: String| ProbeFailure {
                status: BackendStatus::NoHardware,
                detail,
            };
            // SAFETY: `cuInit(0)` is the documented CUDA driver API initialization entry point.
            let rc = unsafe { (cuda.init)(0) };
            if rc != CUDA_SUCCESS {
                return Err(no_hw(format!(
                    "cuInit(0) failed: {}",
                    cuda_error_name(cuda.get_error_name, rc)
                )));
            }
            let mut count: c_int = 0;
            // SAFETY: `count` is valid writable storage.
            let rc = unsafe { (cuda.device_get_count)(&mut count) };
            if rc != CUDA_SUCCESS || count <= 0 {
                return Err(no_hw(format!(
                    "no CUDA device available (cuDeviceGetCount: {}, count={count})",
                    cuda_error_name(cuda.get_error_name, rc)
                )));
            }
            let mut device: CuDevice = 0;
            // SAFETY: Ordinal 0 is within `0..count`; `device` is valid writable storage.
            let rc = unsafe { (cuda.device_get)(&mut device, 0) };
            if rc != CUDA_SUCCESS {
                return Err(no_hw(format!(
                    "cuDeviceGet(0) failed: {}",
                    cuda_error_name(cuda.get_error_name, rc)
                )));
            }
            let mut driver_version: c_int = 0;
            // SAFETY: `driver_version` is valid writable storage.
            let _ = unsafe { (cuda.driver_get_version)(&mut driver_version) };

            let mut rt = Self {
                cuda,
                cuvid,
                device,
                version: format!(
                    "nvdec (CUDA driver API {}.{})",
                    driver_version / 1000,
                    (driver_version % 1000) / 10
                ),
                caps: [CodecCaps {
                    supported: false,
                    min_width: 0,
                    min_height: 0,
                    max_width: 0,
                    max_height: 0,
                    max_mb_count: 0,
                }; 4],
                _libs: [cuda_lib, cuvid_lib],
            };

            let mut caps = rt.caps;
            {
                let ctx = PrimaryContext::retain(&rt).map_err(|e| no_hw(e.to_string()))?;
                let _current = ctx.push(&rt).map_err(|e| no_hw(e.to_string()))?;
                for (slot, &codec) in caps.iter_mut().zip(CAPS_CODECS.iter()) {
                    let cuda_id = cuda_codec(codec).unwrap_or_default();
                    *slot = query_caps(&rt.cuvid, cuda_id).map_err(|rc| {
                        no_hw(format!(
                            "cuvidGetDecoderCaps({codec}) failed: {}",
                            rt.error_name(rc)
                        ))
                    })?;
                }
            }
            rt.caps = caps;
            Ok(rt)
        }
    }

    fn cuda_error_name(
        get_error_name: Option<unsafe extern "C" fn(CuResult, *mut *const c_char) -> CuResult>,
        rc: CuResult,
    ) -> String {
        if let Some(f) = get_error_name {
            let mut name: *const c_char = null();
            // SAFETY: `cuGetErrorName` writes a pointer to a static NUL-terminated string.
            if unsafe { f(rc, &mut name) } == CUDA_SUCCESS && !name.is_null() {
                // SAFETY: CUDA guarantees `name` points to a static NUL-terminated C string.
                let s = unsafe { std::ffi::CStr::from_ptr(name) };
                return format!("{} ({rc})", s.to_string_lossy());
            }
        }
        format!("CUDA error {rc}")
    }

    fn query_caps(cuvid: &CuvidApi, cuda_codec: c_int) -> Result<CodecCaps, CuResult> {
        // SAFETY: All-zero is a valid `CUVIDDECODECAPS` (integers only).
        let mut caps: CuvidDecodeCaps = unsafe { std::mem::zeroed() };
        caps.codec_type = cuda_codec;
        caps.chroma_format = CUDA_VIDEO_CHROMA_420;
        caps.bit_depth_minus8 = 0;
        // SAFETY: Valid caps struct; a CUDA context is current on this thread.
        let rc = unsafe { (cuvid.get_decoder_caps)(&mut caps) };
        if rc != CUDA_SUCCESS {
            return Err(rc);
        }
        Ok(CodecCaps {
            supported: caps.is_supported != 0,
            min_width: u32::from(caps.min_width),
            min_height: u32::from(caps.min_height),
            max_width: caps.max_width,
            max_height: caps.max_height,
            max_mb_count: caps.max_mb_count,
        })
    }

    /// Retained device-0 primary context, released on drop.
    struct PrimaryContext {
        ctx: CuContext,
        device: CuDevice,
        release: unsafe extern "C" fn(CuDevice) -> CuResult,
    }

    impl PrimaryContext {
        fn retain(rt: &Runtime) -> Result<Self, CodecError> {
            let mut ctx: CuContext = null_mut();
            // SAFETY: `ctx` is valid writable storage; `rt.device` came from `cuDeviceGet`.
            let rc = unsafe { (rt.cuda.primary_ctx_retain)(&mut ctx, rt.device) };
            if rc != CUDA_SUCCESS || ctx.is_null() {
                return Err(backend_failed(format!(
                    "cuDevicePrimaryCtxRetain failed: {}",
                    rt.error_name(rc)
                )));
            }
            Ok(Self {
                ctx,
                device: rt.device,
                release: rt.cuda.primary_ctx_release,
            })
        }

        fn push<'a>(&self, rt: &'a Runtime) -> Result<CurrentContext<'a>, CodecError> {
            CurrentContext::push(rt, self.ctx)
        }
    }

    impl Drop for PrimaryContext {
        fn drop(&mut self) {
            // SAFETY: Releases the single reference taken by `cuDevicePrimaryCtxRetain`; the
            // CUDA driver library stays loaded (owned by the runtime) for the process lifetime
            // or until after this guard drops.
            let _ = unsafe { (self.release)(self.device) };
        }
    }

    /// RAII `cuCtxPushCurrent` / `cuCtxPopCurrent` scope binding a context to this thread.
    struct CurrentContext<'a> {
        rt: &'a Runtime,
    }

    impl<'a> CurrentContext<'a> {
        fn push(rt: &'a Runtime, ctx: CuContext) -> Result<Self, CodecError> {
            // SAFETY: `ctx` is a live retained primary context.
            let rc = unsafe { (rt.cuda.ctx_push_current)(ctx) };
            if rc != CUDA_SUCCESS {
                return Err(backend_failed(format!(
                    "cuCtxPushCurrent failed: {}",
                    rt.error_name(rc)
                )));
            }
            Ok(Self { rt })
        }
    }

    impl Drop for CurrentContext<'_> {
        fn drop(&mut self) {
            let mut popped: CuContext = null_mut();
            // SAFETY: Pops the context pushed in `CurrentContext::push` on this same thread.
            let _ = unsafe { (self.rt.cuda.ctx_pop_current)(&mut popped) };
        }
    }

    fn backend_failed(detail: String) -> CodecError {
        CodecError::BackendFailed {
            backend: CodecBackendId::Nvdec,
            detail,
        }
    }

    pub(super) fn probe(codec: VideoCodec) -> BackendProbe {
        let rt = match runtime() {
            Ok(rt) => rt,
            Err(f) => return BackendProbe::unavailable(f.status, f.detail.clone()),
        };
        match rt.caps(codec) {
            Some(c) if c.supported => BackendProbe::available(
                true,
                rt.version.clone(),
                format!(
                    "NVDEC {codec} 8-bit 4:2:0 hardware decode ({}x{}..{}x{})",
                    c.min_width, c.min_height, c.max_width, c.max_height
                ),
            ),
            _ => BackendProbe::unavailable(
                BackendStatus::UnsupportedProfile,
                format!("cuvidGetDecoderCaps reports {codec} 8-bit 4:2:0 unsupported on this GPU"),
            ),
        }
    }

    fn check_caps(codec: VideoCodec, caps: CodecCaps, w: u32, h: u32) -> Result<(), CodecError> {
        if !caps.supported {
            return Err(CodecError::UnsupportedProfile(format!(
                "NVDEC does not support {codec} 8-bit 4:2:0 on this GPU"
            )));
        }
        if w < caps.min_width || h < caps.min_height || w > caps.max_width || h > caps.max_height {
            return Err(CodecError::UnsupportedProfile(format!(
                "{codec} {w}x{h} is outside NVDEC cuvidGetDecoderCaps range {}x{}..{}x{}",
                caps.min_width, caps.min_height, caps.max_width, caps.max_height
            )));
        }
        let mbs = u64::from(w.div_ceil(16)) * u64::from(h.div_ceil(16));
        if caps.max_mb_count > 0 && mbs > u64::from(caps.max_mb_count) {
            return Err(CodecError::UnsupportedProfile(format!(
                "{codec} {w}x{h} ({mbs} macroblocks) exceeds NVDEC nMaxMBCount {}",
                caps.max_mb_count
            )));
        }
        Ok(())
    }

    pub(super) fn create(config: &VideoStreamConfig) -> Result<Box<dyn VideoDecoder>, CodecError> {
        let rt = runtime().map_err(|f| backend_failed(f.detail.clone()))?;
        let cuda_id = cuda_codec(config.codec).ok_or_else(|| {
            CodecError::UnsupportedProfile(format!("`{}` is not an NVDEC codec", config.codec))
        })?;
        let caps = rt.caps(config.codec).ok_or_else(|| {
            CodecError::UnsupportedProfile(format!("no NVDEC caps for `{}`", config.codec))
        })?;
        if config.width > 0 && config.height > 0 {
            check_caps(config.codec, caps, config.width, config.height)?;
        } else if !caps.supported {
            return Err(CodecError::UnsupportedProfile(format!(
                "NVDEC does not support {} 8-bit 4:2:0 on this GPU",
                config.codec
            )));
        }
        let ingest = bitstream::Ingest::from_extradata(config.codec, &config.extradata)?;
        NvdecVideoDecoder::open(rt, config.codec, cuda_id, caps, config.limits, ingest)
            .map(|d| Box::new(d) as Box<dyn VideoDecoder>)
    }

    // ---------------------------------------------------------------------------------------
    // Decoder
    // ---------------------------------------------------------------------------------------

    /// Planar YUV420p frame staged out of the display callback.
    struct StagedFrame {
        width: u32,
        height: u32,
        pts: i64,
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct SurfaceFormat {
        coded_width: u32,
        coded_height: u32,
        display: (i32, i32, i32, i32),
        progressive: bool,
        num_surfaces: u32,
    }

    /// State shared with the NVCUVID parser callbacks via `pUserData`.
    struct CallbackState {
        rt: &'static Runtime,
        ctx_lock: CuVideoCtxLock,
        codec: VideoCodec,
        cuda_codec: c_int,
        caps: CodecCaps,
        limits: DecodeLimits,
        decoder: CuVideoDecoder,
        surface: Option<SurfaceFormat>,
        out_width: u32,
        out_height: u32,
        ready: VecDeque<StagedFrame>,
        pool: Vec<StagedFrame>,
        staging: Vec<u8>,
        error: Option<CodecError>,
        /// Why the parser's current sequence was refused (`DecodeLimits`, caps, profile).
        /// Pictures of that sequence that arrive without their own sequence header (AV1 inter
        /// temporal units) make `cuvidParseVideoData` fail without calling back, so this keeps
        /// the real cause until a sequence is accepted or the decoder is flushed.
        rejected_sequence: Option<CodecError>,
        displayed: u64,
    }

    impl CallbackState {
        fn fail(&mut self, err: CodecError) -> c_int {
            if self.error.is_none() {
                self.error = Some(err);
            }
            0
        }

        fn destroy_decoder(&mut self) {
            if !self.decoder.is_null() {
                // SAFETY: `self.decoder` was created by `cuvidCreateDecoder` and is owned here;
                // the caller has the CUDA context current.
                let _ = unsafe { (self.rt.cuvid.destroy_decoder)(self.decoder) };
                self.decoder = null_mut();
            }
        }

        fn on_sequence(&mut self, fmt: &CuvideoFormat) -> c_int {
            let surfaces = self.accept_sequence(fmt);
            self.rejected_sequence = if surfaces == 0 {
                self.error.clone()
            } else {
                None
            };
            surfaces
        }

        fn accept_sequence(&mut self, fmt: &CuvideoFormat) -> c_int {
            if fmt.codec != self.cuda_codec {
                return self.fail(CodecError::InvalidBitstream(format!(
                    "NVDEC parser reported codec {} for a {} stream",
                    fmt.codec, self.codec
                )));
            }
            if fmt.chroma_format != CUDA_VIDEO_CHROMA_420
                || fmt.bit_depth_luma_minus8 != 0
                || fmt.bit_depth_chroma_minus8 != 0
            {
                return self.fail(CodecError::UnsupportedProfile(format!(
                    "NVDEC backend decodes 8-bit 4:2:0 only (stream chroma_format={}, bit depth {})",
                    fmt.chroma_format,
                    u32::from(fmt.bit_depth_luma_minus8) + 8
                )));
            }
            let coded_w = fmt.coded_width;
            let coded_h = fmt.coded_height;
            let disp_w = fmt.display_right.saturating_sub(fmt.display_left);
            let disp_h = fmt.display_bottom.saturating_sub(fmt.display_top);
            let (display, out_w, out_h) = match (u32::try_from(disp_w), u32::try_from(disp_h)) {
                (Ok(w), Ok(h)) if w > 0 && h > 0 && w <= coded_w && h <= coded_h => (
                    (
                        fmt.display_left,
                        fmt.display_top,
                        fmt.display_right,
                        fmt.display_bottom,
                    ),
                    w,
                    h,
                ),
                _ => (
                    (
                        0,
                        0,
                        i32::try_from(coded_w).unwrap_or(0),
                        i32::try_from(coded_h).unwrap_or(0),
                    ),
                    coded_w,
                    coded_h,
                ),
            };
            for (w, h) in [(coded_w, coded_h), (out_w, out_h)] {
                if let Err(e) = self.limits.check_dimensions(w, h, 4) {
                    return self.fail(CodecError::LimitsExceeded(e));
                }
            }
            if let Err(e) = check_caps(self.codec, self.caps, coded_w, coded_h) {
                return self.fail(e);
            }
            if i16::try_from(coded_w).is_err() || i16::try_from(coded_h).is_err() {
                return self.fail(CodecError::UnsupportedProfile(format!(
                    "{coded_w}x{coded_h} exceeds NVDEC display-rect range"
                )));
            }
            let num_surfaces = match u32::from(fmt.min_num_decode_surfaces) {
                0 => 20,
                n => n,
            };
            let format = SurfaceFormat {
                coded_width: coded_w,
                coded_height: coded_h,
                display,
                progressive: fmt.progressive_sequence != 0,
                num_surfaces,
            };
            if self.surface == Some(format) && !self.decoder.is_null() {
                return c_int::try_from(num_surfaces).unwrap_or(1);
            }
            // Resolution/format change (or first sequence): previously displayed frames were
            // already copied out, so the old decoder can be torn down safely.
            self.destroy_decoder();
            self.surface = None;

            let to_i16 = |v: i32| i16::try_from(v).unwrap_or(0);
            let info = CuvidDecodeCreateInfo {
                width: c_ulong::from(coded_w),
                height: c_ulong::from(coded_h),
                num_decode_surfaces: c_ulong::from(num_surfaces),
                codec_type: self.cuda_codec,
                chroma_format: CUDA_VIDEO_CHROMA_420,
                creation_flags: CUDA_VIDEO_CREATE_PREFER_CUVID,
                bit_depth_minus8: 0,
                intra_decode_only: 0,
                max_width: c_ulong::from(coded_w),
                max_height: c_ulong::from(coded_h),
                reserved1: 0,
                display_area: Rect16 {
                    left: to_i16(display.0),
                    top: to_i16(display.1),
                    right: to_i16(display.2),
                    bottom: to_i16(display.3),
                },
                output_format: CUDA_VIDEO_SURFACE_NV12,
                deinterlace_mode: if format.progressive {
                    CUDA_VIDEO_DEINTERLACE_WEAVE
                } else {
                    CUDA_VIDEO_DEINTERLACE_ADAPTIVE
                },
                target_width: c_ulong::from(out_w),
                target_height: c_ulong::from(out_h),
                num_output_surfaces: 2,
                vid_lock: self.ctx_lock,
                target_rect: Rect16::default(),
                enable_histogram: 0,
                reserved2: [0; 4],
            };
            let mut info = info;
            let mut decoder: CuVideoDecoder = null_mut();
            // SAFETY: Fully initialized create-info; CUDA context is current (pushed by caller).
            let rc = unsafe { (self.rt.cuvid.create_decoder)(&mut decoder, &mut info) };
            if rc != CUDA_SUCCESS || decoder.is_null() {
                return self.fail(backend_failed(format!(
                    "cuvidCreateDecoder({} {coded_w}x{coded_h}, {num_surfaces} surfaces) failed: {}",
                    self.codec,
                    self.rt.error_name(rc)
                )));
            }
            self.decoder = decoder;
            self.surface = Some(format);
            self.out_width = out_w;
            self.out_height = out_h;
            c_int::try_from(num_surfaces).unwrap_or(1)
        }

        fn on_decode(&mut self, pic: *mut c_void) -> c_int {
            let Some(surface) = self.surface else {
                return self.fail(CodecError::InvalidBitstream(
                    "NVDEC picture decode requested before any sequence header".into(),
                ));
            };
            if self.decoder.is_null() || pic.is_null() {
                return self.fail(CodecError::InvalidBitstream(
                    "NVDEC picture decode without an active decoder".into(),
                ));
            }
            // SAFETY: `pic` points to the parser-owned `CUVIDPICPARAMS`, whose third `int`
            // field is `CurrPicIdx`.
            let idx = unsafe {
                pic.cast::<u8>()
                    .add(PICPARAMS_CURR_PIC_IDX_OFFSET)
                    .cast::<c_int>()
                    .read_unaligned()
            };
            if idx < 0 || u32::try_from(idx).is_ok_and(|i| i >= surface.num_surfaces) {
                return self.fail(CodecError::InvalidBitstream(format!(
                    "NVDEC parser picture index {idx} outside {} decode surfaces",
                    surface.num_surfaces
                )));
            }
            // SAFETY: `self.decoder` is live; `pic` is the parser-provided picture params.
            let rc = unsafe { (self.rt.cuvid.decode_picture)(self.decoder, pic) };
            if rc != CUDA_SUCCESS {
                return self.fail(CodecError::InvalidBitstream(format!(
                    "cuvidDecodePicture failed: {}",
                    self.rt.error_name(rc)
                )));
            }
            1
        }

        fn on_display(&mut self, info: &CuvidParserDispInfo) -> c_int {
            if self.decoder.is_null() {
                return self.fail(CodecError::InvalidBitstream(
                    "NVDEC display callback without an active decoder".into(),
                ));
            }
            if self.displayed >= self.limits.max_frames {
                return self.fail(CodecError::LimitsExceeded(format!(
                    "decoded frame count exceeds DecodeLimits max_frames {}",
                    self.limits.max_frames
                )));
            }
            if let Some(get_status) = self.rt.cuvid.get_decode_status {
                // SAFETY: All-zero is a valid `CUVIDGETDECODESTATUS`.
                let mut status: CuvidGetDecodeStatus = unsafe { std::mem::zeroed() };
                // SAFETY: Live decoder, parser-provided picture index, valid out struct.
                let rc = unsafe { get_status(self.decoder, info.picture_index, &mut status) };
                if rc == CUDA_SUCCESS && status.decode_status == CUVID_DECODE_STATUS_ERROR {
                    // Drop the corrupt picture and surface the error from `push_packet`.
                    return self.fail(CodecError::InvalidBitstream(format!(
                        "NVDEC reported a decode error for picture {}",
                        info.picture_index
                    )));
                }
            }

            // SAFETY: All-zero is a valid `CUVIDPROCPARAMS` (integers and null pointers).
            let mut proc_params: CuvidProcParams = unsafe { std::mem::zeroed() };
            proc_params.progressive_frame = info.progressive_frame;
            proc_params.top_field_first = info.top_field_first;
            proc_params.second_field = 0;
            proc_params.unpaired_field = c_int::from(info.repeat_first_field < 0);
            let mut dptr: CuDevicePtr = 0;
            let mut pitch: c_uint = 0;
            // SAFETY: Live decoder; valid out-pointers; CUDA context is current.
            let rc = unsafe {
                (self.rt.cuvid.map_video_frame)(
                    self.decoder,
                    info.picture_index,
                    &mut dptr,
                    &mut pitch,
                    &mut proc_params,
                )
            };
            if rc != CUDA_SUCCESS || dptr == 0 {
                return self.fail(backend_failed(format!(
                    "cuvidMapVideoFrame64 failed: {}",
                    self.rt.error_name(rc)
                )));
            }
            let copy = self.copy_mapped(dptr, pitch as usize, info.timestamp);
            // SAFETY: Unmaps the frame mapped above.
            let _ = unsafe { (self.rt.cuvid.unmap_video_frame)(self.decoder, dptr) };
            match copy {
                Ok(()) => {
                    self.displayed += 1;
                    1
                }
                Err(e) => self.fail(e),
            }
        }

        fn copy_mapped(
            &mut self,
            dptr: CuDevicePtr,
            pitch: usize,
            pts: i64,
        ) -> Result<(), CodecError> {
            let w = self.out_width as usize;
            let h = self.out_height as usize;
            if w == 0 || h == 0 || pitch < w {
                return Err(backend_failed(format!(
                    "invalid NVDEC surface geometry {w}x{h} pitch {pitch}"
                )));
            }
            let luma_rows = (h + 1) & !1;
            let chroma_rows = h.div_ceil(2);
            let total = pitch
                .checked_mul(luma_rows + chroma_rows)
                .ok_or_else(|| backend_failed("NVDEC surface size overflow".into()))?;
            if total > self.limits.max_bytes.saturating_mul(2) {
                return Err(CodecError::LimitsExceeded(format!(
                    "NVDEC surface {total} bytes exceeds DecodeLimits"
                )));
            }
            self.staging.resize(total, 0);
            // SAFETY: `staging` has `total` writable bytes; `dptr` maps a `pitch`-strided NV12
            // surface of `luma_rows + chroma_rows` rows; CUDA context is current.
            let rc = unsafe {
                (self.rt.cuda.memcpy_dtoh)(self.staging.as_mut_ptr().cast(), dptr, total)
            };
            if rc != CUDA_SUCCESS {
                return Err(backend_failed(format!(
                    "cuMemcpyDtoH failed: {}",
                    self.rt.error_name(rc)
                )));
            }

            let (cw, ch) = VideoFrame::chroma_dimensions(self.out_width, self.out_height);
            let (cw, ch) = (cw as usize, ch as usize);
            let mut frame = self.pool.pop().unwrap_or(StagedFrame {
                width: 0,
                height: 0,
                pts: 0,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
            });
            frame.width = self.out_width;
            frame.height = self.out_height;
            frame.pts = pts;
            frame.y.resize(w * h, 0);
            frame.u.resize(cw * ch, 0);
            frame.v.resize(cw * ch, 0);
            for row in 0..h {
                let src = &self.staging[row * pitch..row * pitch + w];
                frame.y[row * w..(row + 1) * w].copy_from_slice(src);
            }
            let uv_base = pitch * luma_rows;
            for row in 0..ch {
                let src = &self.staging[uv_base + row * pitch..uv_base + row * pitch + cw * 2];
                let (u_row, v_row) = (
                    &mut frame.u[row * cw..(row + 1) * cw],
                    &mut frame.v[row * cw..(row + 1) * cw],
                );
                let (pairs, _) = src.as_chunks::<2>();
                for ((u, v), &[cb, cr]) in u_row.iter_mut().zip(v_row.iter_mut()).zip(pairs) {
                    *u = cb;
                    *v = cr;
                }
            }
            self.ready.push_back(frame);
            Ok(())
        }
    }

    unsafe extern "C" fn sequence_callback(user: *mut c_void, fmt: *mut CuvideoFormat) -> c_int {
        if user.is_null() || fmt.is_null() {
            return 0;
        }
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `user` is the decoder's live `CallbackState` (no other borrow is active
            // while the parser runs); `fmt` is the parser-owned format struct.
            let (state, fmt) = unsafe { (&mut *user.cast::<CallbackState>(), &*fmt) };
            state.on_sequence(fmt)
        }))
        .unwrap_or(0)
    }

    unsafe extern "C" fn decode_callback(user: *mut c_void, pic: *mut c_void) -> c_int {
        if user.is_null() {
            return 0;
        }
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: See `sequence_callback`.
            let state = unsafe { &mut *user.cast::<CallbackState>() };
            state.on_decode(pic)
        }))
        .unwrap_or(0)
    }

    unsafe extern "C" fn display_callback(
        user: *mut c_void,
        info: *mut CuvidParserDispInfo,
    ) -> c_int {
        if user.is_null() {
            return 0;
        }
        if info.is_null() {
            // End-of-stream notification carries no picture.
            return 1;
        }
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: See `sequence_callback`; `info` is the parser-owned display info.
            let (state, info) = unsafe { (&mut *user.cast::<CallbackState>(), *info) };
            state.on_display(&info)
        }))
        .unwrap_or(0)
    }

    /// NVDEC [`VideoDecoder`] driving NVIDIA's built-in bitstream parser.
    struct NvdecVideoDecoder {
        rt: &'static Runtime,
        ctx: PrimaryContext,
        parser: CuVideoParser,
        /// Heap-pinned callback state (`Box::into_raw`), freed in `Drop`.
        state: *mut CallbackState,
        ingest: bitstream::Ingest,
        scratch: Vec<u8>,
    }

    // SAFETY: The decoder exclusively owns its parser, decoder, context lock, and callback
    // state; every CUDA call re-binds the retained primary context to the calling thread, and
    // `&mut self` methods serialize all access.
    unsafe impl Send for NvdecVideoDecoder {}

    impl NvdecVideoDecoder {
        fn open(
            rt: &'static Runtime,
            codec: VideoCodec,
            cuda_codec: c_int,
            caps: CodecCaps,
            limits: DecodeLimits,
            ingest: bitstream::Ingest,
        ) -> Result<Self, CodecError> {
            let ctx = PrimaryContext::retain(rt)?;
            let mut ctx_lock: CuVideoCtxLock = null_mut();
            // SAFETY: `ctx_lock` is valid writable storage; `ctx.ctx` is a live context.
            let rc = unsafe { (rt.cuvid.ctx_lock_create)(&mut ctx_lock, ctx.ctx) };
            if rc != CUDA_SUCCESS {
                return Err(backend_failed(format!(
                    "cuvidCtxLockCreate failed: {}",
                    rt.error_name(rc)
                )));
            }
            let state = Box::into_raw(Box::new(CallbackState {
                rt,
                ctx_lock,
                codec,
                cuda_codec,
                caps,
                limits,
                decoder: null_mut(),
                surface: None,
                out_width: 0,
                out_height: 0,
                ready: VecDeque::new(),
                pool: Vec::new(),
                staging: Vec::new(),
                error: None,
                rejected_sequence: None,
                displayed: 0,
            }));
            let mut dec = Self {
                rt,
                ctx,
                parser: null_mut(),
                state,
                ingest,
                scratch: Vec::new(),
            };
            let mut params = CuvidParserParams {
                codec_type: cuda_codec,
                max_num_decode_surfaces: 1,
                clock_rate: 0,
                error_threshold: 0,
                max_display_delay: 1,
                annexb_bits: 0,
                reserved1: [0; 4],
                user_data: state.cast(),
                sequence_callback: Some(sequence_callback),
                decode_picture: Some(decode_callback),
                display_picture: Some(display_callback),
                get_operating_point: None,
                get_sei_msg: None,
                reserved2: [null_mut(); 5],
                ext_video_info: null_mut(),
            };
            let _current = dec.ctx.push(rt)?;
            let mut parser: CuVideoParser = null_mut();
            // SAFETY: Fully initialized parser params whose `user_data` outlives the parser.
            let rc = unsafe { (rt.cuvid.create_video_parser)(&mut parser, &mut params) };
            if rc != CUDA_SUCCESS || parser.is_null() {
                return Err(backend_failed(format!(
                    "cuvidCreateVideoParser({codec}) failed: {}",
                    rt.error_name(rc)
                )));
            }
            dec.parser = parser;
            Ok(dec)
        }

        fn state(&mut self) -> &mut CallbackState {
            // SAFETY: `self.state` is a live `Box::into_raw` allocation; no parser call is in
            // flight while `&mut self` is held outside `parse`.
            unsafe { &mut *self.state }
        }

        fn parse(
            &mut self,
            flags: c_ulong,
            payload: *const u8,
            len: usize,
            pts: i64,
        ) -> Result<(), CodecError> {
            let mut packet = CuvidSourceDataPacket {
                flags,
                payload_size: c_ulong::try_from(len)
                    .map_err(|_| CodecError::LimitsExceeded("packet too large".into()))?,
                payload,
                timestamp: pts,
            };
            let rc = {
                let _current = self.ctx.push(self.rt)?;
                // SAFETY: Live parser; `packet` references `len` readable bytes that stay alive
                // for the call. Callbacks access `self.state` exclusively during this call.
                unsafe { (self.rt.cuvid.parse_video_data)(self.parser, &mut packet) }
            };
            if let Some(err) = self.state().error.take() {
                return Err(err);
            }
            if rc != CUDA_SUCCESS {
                if let Some(err) = self.state().rejected_sequence.clone() {
                    return Err(err);
                }
                return Err(CodecError::InvalidBitstream(format!(
                    "cuvidParseVideoData failed: {}",
                    self.rt.error_name(rc)
                )));
            }
            Ok(())
        }
    }

    impl VideoDecoder for NvdecVideoDecoder {
        fn backend(&self) -> CodecBackendId {
            CodecBackendId::Nvdec
        }

        fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError> {
            if pkt.data.is_empty() {
                return Ok(());
            }
            let max_bytes = self.state().limits.max_bytes;
            if pkt.data.len() > max_bytes {
                return Err(CodecError::LimitsExceeded(format!(
                    "packet of {} bytes exceeds DecodeLimits max_bytes {max_bytes}",
                    pkt.data.len()
                )));
            }
            let mut scratch = std::mem::take(&mut self.scratch);
            let res = self
                .ingest
                .prepare(pkt.data, &mut scratch)
                .and_then(|payload| {
                    let (ptr, len) = match payload {
                        Some(()) => (scratch.as_ptr(), scratch.len()),
                        None => (pkt.data.as_ptr(), pkt.data.len()),
                    };
                    self.parse(CUVID_PKT_TIMESTAMP, ptr, len, pkt.pts)
                });
            self.scratch = scratch;
            res
        }

        fn pull_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError> {
            let state = self.state();
            let Some(frame) = state.ready.pop_front() else {
                return Ok(false);
            };
            out.width = frame.width;
            out.height = frame.height;
            out.pts = frame.pts;
            out.y.clear();
            out.y.extend_from_slice(&frame.y);
            out.u.clear();
            out.u.extend_from_slice(&frame.u);
            out.v.clear();
            out.v.extend_from_slice(&frame.v);
            state.pool.push(frame);
            Ok(true)
        }

        fn flush(&mut self) -> Result<(), CodecError> {
            self.ingest.reset();
            let res = self.parse(CUVID_PKT_ENDOFSTREAM, null(), 0, 0);
            // A refused sequence ends with its stream; the next stream starts clean.
            self.state().rejected_sequence = None;
            res
        }
    }

    impl Drop for NvdecVideoDecoder {
        fn drop(&mut self) {
            let current = self.ctx.push(self.rt);
            if !self.parser.is_null() {
                // SAFETY: Parser created by `cuvidCreateVideoParser`, destroyed exactly once.
                let _ = unsafe { (self.rt.cuvid.destroy_video_parser)(self.parser) };
                self.parser = null_mut();
            }
            // SAFETY: `self.state` came from `Box::into_raw` and the parser (its only other
            // user) is destroyed above.
            let mut state = unsafe { Box::from_raw(self.state) };
            if current.is_ok() {
                state.destroy_decoder();
            }
            if !state.ctx_lock.is_null() {
                // SAFETY: Lock created by `cuvidCtxLockCreate`, destroyed exactly once.
                let _ = unsafe { (self.rt.cuvid.ctx_lock_destroy)(state.ctx_lock) };
            }
            drop(current);
            // `self.ctx` (retained primary context) is released after this body.
        }
    }

    /// Bitstream ingestion helpers: Annex B / `avcC` / `hvcC` / `av1C` extradata handling and
    /// length-prefixed → Annex B packet conversion for NVIDIA's parser.
    pub(super) mod bitstream {
        use crate::codec::types::{CodecError, VideoCodec};

        const START_CODE: [u8; 4] = [0, 0, 0, 1];

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub(crate) struct Ingest {
            /// Parameter sets / sequence header to prepend before the next packet.
            prefix: Vec<u8>,
            pending_prefix: bool,
            /// `Some(n)` when extradata was `avcC`/`hvcC` (length-prefixed NAL packets).
            nal_length_size: Option<usize>,
        }

        fn is_annexb(data: &[u8]) -> bool {
            data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
        }

        fn invalid(msg: &str) -> CodecError {
            CodecError::InvalidBitstream(msg.to_string())
        }

        fn read_u16(data: &[u8], pos: usize) -> Result<usize, CodecError> {
            data.get(pos..pos + 2)
                .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                .ok_or_else(|| invalid("truncated codec configuration record"))
        }

        fn push_nal(
            out: &mut Vec<u8>,
            data: &[u8],
            pos: usize,
            len: usize,
        ) -> Result<(), CodecError> {
            let nal = data
                .get(pos..pos + len)
                .ok_or_else(|| invalid("truncated parameter set in codec configuration record"))?;
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(nal);
            Ok(())
        }

        /// Parses an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord`.
        pub(crate) fn parse_avcc(data: &[u8]) -> Result<(Vec<u8>, usize), CodecError> {
            if data.len() < 7 || data[0] != 1 {
                return Err(invalid("malformed avcC record"));
            }
            let nal_len = usize::from(data[4] & 0x03) + 1;
            let mut out = Vec::new();
            let mut pos = 5;
            let num_sps = usize::from(data[pos] & 0x1F);
            pos += 1;
            for _ in 0..num_sps {
                let len = read_u16(data, pos)?;
                push_nal(&mut out, data, pos + 2, len)?;
                pos += 2 + len;
            }
            let num_pps = usize::from(
                *data
                    .get(pos)
                    .ok_or_else(|| invalid("avcC record missing PPS count"))?,
            );
            pos += 1;
            for _ in 0..num_pps {
                let len = read_u16(data, pos)?;
                push_nal(&mut out, data, pos + 2, len)?;
                pos += 2 + len;
            }
            Ok((out, nal_len))
        }

        /// Parses an ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord`.
        pub(crate) fn parse_hvcc(data: &[u8]) -> Result<(Vec<u8>, usize), CodecError> {
            if data.len() < 23 || data[0] != 1 {
                return Err(invalid("malformed hvcC record"));
            }
            let nal_len = usize::from(data[21] & 0x03) + 1;
            let num_arrays = usize::from(data[22]);
            let mut out = Vec::new();
            let mut pos = 23;
            for _ in 0..num_arrays {
                if pos >= data.len() {
                    return Err(invalid("truncated hvcC NAL array"));
                }
                pos += 1; // array_completeness | reserved | NAL_unit_type
                let count = read_u16(data, pos)?;
                pos += 2;
                for _ in 0..count {
                    let len = read_u16(data, pos)?;
                    push_nal(&mut out, data, pos + 2, len)?;
                    pos += 2 + len;
                }
            }
            Ok((out, nal_len))
        }

        /// Returns `true` when `data` is exactly a sequence of `nal_len`-byte length-prefixed,
        /// non-empty NAL units.
        pub(crate) fn walks_length_prefixed(data: &[u8], nal_len: usize) -> bool {
            let mut pos = 0;
            while pos < data.len() {
                let Some(hdr) = data.get(pos..pos + nal_len) else {
                    return false;
                };
                let len = hdr
                    .iter()
                    .fold(0_usize, |acc, &b| (acc << 8) | usize::from(b));
                if len == 0 || len > data.len() - pos - nal_len {
                    return false;
                }
                pos += nal_len + len;
            }
            !data.is_empty()
        }

        /// Converts one length-prefixed (`avcC`/`hvcC` style) access unit to Annex B.
        pub(crate) fn length_prefixed_to_annexb(
            data: &[u8],
            nal_len: usize,
            out: &mut Vec<u8>,
        ) -> Result<(), CodecError> {
            let mut pos = 0;
            while pos < data.len() {
                let hdr = data
                    .get(pos..pos + nal_len)
                    .ok_or_else(|| invalid("truncated NAL length prefix"))?;
                let len = hdr
                    .iter()
                    .fold(0_usize, |acc, &b| (acc << 8) | usize::from(b));
                pos += nal_len;
                let nal = data
                    .get(pos..pos + len)
                    .ok_or_else(|| invalid("NAL length prefix exceeds packet size"))?;
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(nal);
                pos += len;
            }
            Ok(())
        }

        impl Ingest {
            pub(crate) fn from_extradata(
                codec: VideoCodec,
                extradata: &[u8],
            ) -> Result<Self, CodecError> {
                let mut ingest = Self {
                    prefix: Vec::new(),
                    pending_prefix: false,
                    nal_length_size: None,
                };
                if extradata.is_empty() {
                    return Ok(ingest);
                }
                match codec {
                    VideoCodec::H264 | VideoCodec::Hevc => {
                        if is_annexb(extradata) {
                            ingest.prefix = extradata.to_vec();
                        } else {
                            let (prefix, nal_len) = if codec == VideoCodec::H264 {
                                parse_avcc(extradata)?
                            } else {
                                parse_hvcc(extradata)?
                            };
                            ingest.prefix = prefix;
                            ingest.nal_length_size = Some(nal_len);
                        }
                    }
                    VideoCodec::Av1 => {
                        // `av1C`: 4-byte header (marker bit set) followed by configOBUs.
                        if extradata.len() > 4 && extradata[0] & 0x80 != 0 {
                            ingest.prefix = extradata[4..].to_vec();
                        } else if extradata[0] & 0x80 == 0 {
                            ingest.prefix = extradata.to_vec();
                        }
                    }
                    // VP9 carries no out-of-band configuration the parser needs.
                    VideoCodec::Vp9 | VideoCodec::Vp8 | VideoCodec::Ffv1 | VideoCodec::Mjpeg => {}
                }
                ingest.pending_prefix = !ingest.prefix.is_empty();
                Ok(ingest)
            }

            /// Re-sends the out-of-band configuration after a flush.
            pub(crate) fn reset(&mut self) {
                self.pending_prefix = !self.prefix.is_empty();
            }

            /// Prepares `data` for the parser. Returns `Ok(Some(()))` when the payload was
            /// written to `scratch`, or `Ok(None)` when `data` can be passed through verbatim.
            pub(crate) fn prepare(
                &mut self,
                data: &[u8],
                scratch: &mut Vec<u8>,
            ) -> Result<Option<()>, CodecError> {
                // Length prefixes such as `00 00 01 2C` (a 300-byte NAL) look like Annex B start
                // codes, so a packet that walks cleanly as length-prefixed NALs is treated as such;
                // only otherwise is an Annex B start code honoured.
                let convert = self
                    .nal_length_size
                    .filter(|&n| walks_length_prefixed(data, n) || !is_annexb(data));
                if !self.pending_prefix && convert.is_none() {
                    return Ok(None);
                }
                scratch.clear();
                if self.pending_prefix {
                    scratch.extend_from_slice(&self.prefix);
                }
                match convert {
                    Some(nal_len) => length_prefixed_to_annexb(data, nal_len, scratch)?,
                    None => scratch.extend_from_slice(data),
                }
                self.pending_prefix = false;
                Ok(Some(()))
            }
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn avcc_record_converts_to_annexb_parameter_sets() {
                let avcc = [
                    1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 3, 0x67, 0xAA, 0xBB, 1, 0, 2, 0x68, 0xCC,
                ];
                let (prefix, nal_len) = parse_avcc(&avcc).unwrap();
                assert_eq!(nal_len, 4);
                assert_eq!(
                    prefix,
                    [0, 0, 0, 1, 0x67, 0xAA, 0xBB, 0, 0, 0, 1, 0x68, 0xCC]
                );
                assert!(parse_avcc(&avcc[..10]).is_err());
                assert!(parse_avcc(&[2, 0, 0, 0, 0, 0, 0]).is_err());
            }

            #[test]
            fn hvcc_record_converts_to_annexb_parameter_sets() {
                let mut hvcc = vec![1_u8];
                hvcc.extend_from_slice(&[0; 20]);
                hvcc.push(0x03); // lengthSizeMinusOne = 3
                hvcc.push(2); // numOfArrays
                hvcc.extend_from_slice(&[0x20, 0, 1, 0, 2, 0x40, 0x01]); // VPS
                hvcc.extend_from_slice(&[0x21, 0, 1, 0, 3, 0x42, 0x01, 0x07]); // SPS
                let (prefix, nal_len) = parse_hvcc(&hvcc).unwrap();
                assert_eq!(nal_len, 4);
                assert_eq!(
                    prefix,
                    [0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0x07]
                );
                assert!(parse_hvcc(&hvcc[..hvcc.len() - 1]).is_err());
            }

            #[test]
            fn length_prefixed_packets_convert_and_reject_overruns() {
                let mut out = Vec::new();
                length_prefixed_to_annexb(&[0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x06], 4, &mut out)
                    .unwrap();
                assert_eq!(out, [0, 0, 0, 1, 0x65, 0x88, 0, 0, 0, 1, 0x06]);
                out.clear();
                assert!(length_prefixed_to_annexb(&[0, 0, 0, 9, 0x65], 4, &mut out).is_err());
                assert!(length_prefixed_to_annexb(&[0, 0], 4, &mut out).is_err());
            }

            #[test]
            fn length_prefix_resembling_start_code_is_not_mistaken_for_annexb() {
                // 4-byte length 0x0000_0103 (259 bytes) begins with `00 00 01`.
                let mut pkt = vec![0, 0, 1, 3, 0x41];
                pkt.extend(std::iter::repeat_n(0x9A_u8, 258));
                assert!(walks_length_prefixed(&pkt, 4));
                let avcc = [1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 1, 0x67, 1, 0, 1, 0x68];
                let mut ingest = Ingest::from_extradata(VideoCodec::H264, &avcc).unwrap();
                let mut scratch = Vec::new();
                assert_eq!(ingest.prepare(&pkt, &mut scratch).unwrap(), Some(()));
                assert_eq!(&scratch[..10], &[0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68]);
                assert_eq!(&scratch[10..15], &[0, 0, 0, 1, 0x41]);
                assert_eq!(scratch.len(), 10 + 4 + 259);
                // Genuine Annex B packets still pass through when extradata was avcC.
                let annexb = [0, 0, 0, 1, 0x65, 0x88, 0x84];
                assert!(!walks_length_prefixed(&annexb, 4));
                assert_eq!(ingest.prepare(&annexb, &mut scratch).unwrap(), None);
            }

            #[test]
            fn ingest_prepends_prefix_once_and_again_after_reset() {
                let mut ingest =
                    Ingest::from_extradata(VideoCodec::H264, &[0, 0, 0, 1, 0x67, 0x42]).unwrap();
                let mut scratch = Vec::new();
                assert_eq!(
                    ingest.prepare(&[0, 0, 1, 0x65], &mut scratch).unwrap(),
                    Some(())
                );
                assert_eq!(scratch, [0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x65]);
                assert_eq!(
                    ingest.prepare(&[0, 0, 1, 0x41], &mut scratch).unwrap(),
                    None
                );
                ingest.reset();
                assert_eq!(
                    ingest.prepare(&[0, 0, 1, 0x65], &mut scratch).unwrap(),
                    Some(())
                );

                let mut vp9 = Ingest::from_extradata(VideoCodec::Vp9, &[1, 2, 3]).unwrap();
                assert_eq!(vp9.prepare(&[9, 9], &mut scratch).unwrap(), None);

                let av1 =
                    Ingest::from_extradata(VideoCodec::Av1, &[0x81, 0, 0, 0, 0x0A, 0x01]).unwrap();
                assert_eq!(av1.prefix, [0x0A, 0x01]);
            }
        }
    }
}
