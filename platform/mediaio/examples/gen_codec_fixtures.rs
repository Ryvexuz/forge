//! Reproducible hardware codec test-fixture generator for `platform/mediaio/tests/fixtures/codec/`.
//!
//! - `--video` (Linux NVENC, WP-F1): loads `libnvidia-encode.so.1` via [`DynLib::open_path`]
//!   using an explicit absolute path (keeping `foundation::dynlib`'s runtime
//!   `ALLOWED_UNIX_SYSTEM_LIBS` decode-only), queries live `cuvidGetDecoderCaps`,
//!   `NvEncGetEncodeCaps`, and VA-API `vaQuerySurfaceAttributes` caps, encodes 4 deterministic
//!   `256x256` [`mediaio::pattern::generate_yuv420_frame`] frames to Annex B H.264 and HEVC,
//!   wraps them in MP4 via bundled LGPL `ffmpeg -c:v copy` (stream-copy muxer only), and writes
//!   `PROVENANCE.md` with hardware caps, sizes, and SHA-256 checksums.
//! - `--av1` (Linux NVENC, GAP3-02): royalty-free AV1 counterpart of `--video`. Loads the same
//!   NVENC library via [`DynLib::open_path`], confirms `NV_ENC_CODEC_AV1_GUID` and its Main
//!   profile are enumerated by the GPU (Ada or newer), records AV1 `NvEncGetEncodeCaps`, encodes
//!   the same 4 pattern frames to a low-overhead AV1 OBU stream, writes it as
//!   `pattern_256x256_4f.ivf`, stream-copies it to `pattern_256x256_4f_av1.mp4` (`av01`/`av1C`)
//!   via bundled LGPL `ffmpeg -c:v copy`, and upserts an AV1 section in `PROVENANCE.md`.
//! - `--audio` (Windows Media Foundation, WP-F2 skeleton): reserved entry point for generating
//!   `sine_48khz_05s.mp4` and `sine_48khz_05s.adts` via the inbox Windows MF AAC Encoder MFT.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const DEFAULT_OUT_DIR: &str = "platform/mediaio/tests/fixtures/codec";
const DEFAULT_NVENC_LIB: &str = "/usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Video,
    Av1,
    Audio,
}

struct CliArgs {
    mode: Mode,
    out_dir: PathBuf,
    nvenc_lib: PathBuf,
}

fn usage() -> &'static str {
    "Usage:\n  \
     gen_codec_fixtures --video [--out-dir <dir>] [--nvenc-lib <abs-path>]\n  \
     gen_codec_fixtures --av1 [--out-dir <dir>] [--nvenc-lib <abs-path>]\n  \
     gen_codec_fixtures --audio [--out-dir <dir>]\n\n\
     Options:\n  \
       --video                Generate 256x256 4-frame H.264/HEVC fixtures and PROVENANCE.md (Linux NVENC)\n  \
       --av1                  Generate 256x256 4-frame AV1 .ivf/.mp4 fixtures and their PROVENANCE.md section (Ada NVENC)\n  \
       --audio                Generate 48 kHz 0.5 s AAC fixtures and append PROVENANCE.md (Windows MF, WP-F2)\n  \
       --out-dir <dir>        Output directory (default: platform/mediaio/tests/fixtures/codec)\n  \
       --nvenc-lib <abs-path> Explicit absolute path to libnvidia-encode.so.1\n                         \
                              (default: /usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1)\n  \
       -h, --help             Print this help message"
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut mode: Option<Mode> = None;
    let mut out_dir = PathBuf::from(DEFAULT_OUT_DIR);
    let mut nvenc_lib = PathBuf::from(DEFAULT_NVENC_LIB);

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--video" => {
                if mode.is_some() {
                    return Err("specify exactly one of --video, --av1 or --audio".into());
                }
                mode = Some(Mode::Video);
            }
            "--av1" => {
                if mode.is_some() {
                    return Err("specify exactly one of --video, --av1 or --audio".into());
                }
                mode = Some(Mode::Av1);
            }
            "--audio" => {
                if mode.is_some() {
                    return Err("specify exactly one of --video, --av1 or --audio".into());
                }
                mode = Some(Mode::Audio);
            }
            "--out-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--out-dir requires a directory path".to_string())?;
                if val.trim().is_empty() {
                    return Err("--out-dir must not be empty".into());
                }
                out_dir = PathBuf::from(val);
            }
            "--nvenc-lib" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--nvenc-lib requires an explicit absolute path".to_string())?;
                if val.trim().is_empty() {
                    return Err("--nvenc-lib must not be empty".into());
                }
                nvenc_lib = PathBuf::from(val);
            }
            other => {
                return Err(format!("unknown argument `{other}`\n\n{}", usage()));
            }
        }
    }

    let Some(mode) = mode else {
        return Err(format!(
            "missing required mode flag (--video, --av1 or --audio)\n\n{}",
            usage()
        ));
    };

    Ok(Some(CliArgs {
        mode,
        out_dir,
        nvenc_lib,
    }))
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(Some(cli)) => cli,
        Ok(None) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let result = match cli.mode {
        Mode::Video => run_video_mode(&cli.out_dir, &cli.nvenc_lib),
        Mode::Av1 => run_av1_mode(&cli.out_dir, &cli.nvenc_lib),
        Mode::Audio => run_audio_mode(&cli.out_dir),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("gen_codec_fixtures failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run_video_mode(out_dir: &Path, nvenc_lib: &Path) -> Result<(), String> {
    linux_video::generate_video_fixtures(out_dir, nvenc_lib)
}

#[cfg(not(target_os = "linux"))]
fn run_video_mode(_out_dir: &Path, _nvenc_lib: &Path) -> Result<(), String> {
    Err(
        "--video fixture generation requires Linux with NVIDIA NVENC (`libnvidia-encode.so.1`)"
            .into(),
    )
}

#[cfg(target_os = "linux")]
fn run_av1_mode(out_dir: &Path, nvenc_lib: &Path) -> Result<(), String> {
    linux_video::generate_av1_fixtures(out_dir, nvenc_lib)
}

#[cfg(not(target_os = "linux"))]
fn run_av1_mode(_out_dir: &Path, _nvenc_lib: &Path) -> Result<(), String> {
    Err(
        "--av1 fixture generation requires Linux with an AV1-capable NVIDIA NVENC (Ada or newer, `libnvidia-encode.so.1`)"
            .into(),
    )
}

#[cfg(target_os = "windows")]
fn run_audio_mode(out_dir: &Path) -> Result<(), String> {
    windows_audio::generate_audio_fixtures(out_dir)
}

#[cfg(not(target_os = "windows"))]
fn run_audio_mode(_out_dir: &Path) -> Result<(), String> {
    Err(
        "--audio fixture generation (WP-F2) requires Windows 10/11 with inbox Media Foundation AAC Encoder MFT"
            .into(),
    )
}

#[cfg(target_os = "windows")]
mod windows_audio {
    //! WP-F2 skeleton for generating `sine_48khz_05s.mp4` and `sine_48khz_05s.adts` via the inbox
    //! Windows Media Foundation AAC Encoder MFT (`mfplat.dll` + `mfreadwrite.dll`) and bundled
    //! LGPL `ffmpeg -c:a copy`.

    use std::path::Path;

    use foundation::dynlib::DynLib;

    pub fn generate_audio_fixtures(out_dir: &Path) -> Result<(), String> {
        let mfplat = DynLib::open_system_library("mfplat.dll")
            .map_err(|e| format!("failed to load System32 mfplat.dll: {e}"))?;
        let mfreadwrite = DynLib::open_system_library("mfreadwrite.dll")
            .map_err(|e| format!("failed to load System32 mfreadwrite.dll: {e}"))?;

        // Verify the core Media Foundation entry points required by WP-F2 exist.
        // SAFETY: Symbol existence check only; function pointers are not invoked in the skeleton.
        let _mf_startup: unsafe extern "system" fn(u32, u32) -> i32 = unsafe {
            mfplat
                .symbol_str("MFStartup")
                .map_err(|e| format!("MFStartup missing from mfplat.dll: {e}"))?
        };
        // SAFETY: Symbol existence check only; function pointers are not invoked in the skeleton.
        let _mf_create_sink_writer: unsafe extern "system" fn(
            *const u16,
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
            *mut *mut core::ffi::c_void,
        ) -> i32 = unsafe {
            mfreadwrite
                .symbol_str("MFCreateSinkWriterFromURL")
                .map_err(|e| {
                    format!("MFCreateSinkWriterFromURL missing from mfreadwrite.dll: {e}")
                })?
        };

        Err(format!(
            "WP-F2 Windows Media Foundation AAC fixture generation (`--audio`) is not implemented yet \
             (loaded mfplat.dll and mfreadwrite.dll successfully; target output dir: {})",
            out_dir.display()
        ))
    }
}

#[cfg(target_os = "linux")]
mod linux_video {
    //! Linux NVENC 256x256 4-frame video fixture generator + live hardware cap queries
    //! (`cuvidGetDecoderCaps`, `NvEncGetEncodeCaps`, VA-API `vaQuerySurfaceAttributes`).

    use core::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use core::mem::{offset_of, size_of};
    use std::fmt::Write as _;
    use std::fs::{self, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use foundation::dynlib::DynLib;
    use foundation::sha256::sha256_hex;
    use mediaio::ffmpeg_cli::resolve_ffmpeg;
    use mediaio::h264::parse_annexb_dimensions;
    use mediaio::pattern::generate_yuv420_frame;
    use mediaio::video::VideoFrame;

    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 256;
    const FRAME_COUNT: u32 = 4;
    const FPS: u32 = 30;
    const CONST_QP: u32 = 20;

    // -------------------------------------------------------------------------
    // NVENC 13.0 ABI definitions (verified against NVIDIA Video Codec SDK 13.0)
    // -------------------------------------------------------------------------

    const NVENCAPI_MAJOR_VERSION: u32 = 13;
    const NVENCAPI_MINOR_VERSION: u32 = 0;
    const NVENCAPI_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);

    const fn nvenc_struct_version(ver: u32) -> u32 {
        NVENCAPI_VERSION | (ver << 16) | (0x7 << 28)
    }

    const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nvenc_struct_version(2);
    const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nvenc_struct_version(1);
    const NV_ENC_CAPS_PARAM_VER: u32 = nvenc_struct_version(1);
    const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nvenc_struct_version(7) | (1 << 31);
    const NV_ENC_PRESET_CONFIG_VER: u32 = nvenc_struct_version(5) | (1 << 31);
    const NV_ENC_CONFIG_VER: u32 = nvenc_struct_version(9) | (1 << 31);
    const NV_ENC_CREATE_INPUT_BUFFER_VER: u32 = nvenc_struct_version(2);
    const NV_ENC_LOCK_INPUT_BUFFER_VER: u32 = nvenc_struct_version(1);
    const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nvenc_struct_version(1);
    const NV_ENC_PIC_PARAMS_VER: u32 = nvenc_struct_version(7) | (1 << 31);
    const NV_ENC_LOCK_BITSTREAM_VER: u32 = nvenc_struct_version(2) | (1 << 31);

    const NV_ENC_SUCCESS: i32 = 0;
    const NV_ENC_ERR_NEED_MORE_INPUT: i32 = 17;

    const NV_ENC_DEVICE_TYPE_CUDA: u32 = 1;
    const NV_ENC_TUNING_INFO_HIGH_QUALITY: u32 = 1;
    const NV_ENC_BUFFER_FORMAT_NV12: u32 = 1;
    const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;
    const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 2;
    const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 4;
    const NV_ENC_PIC_FLAG_EOS: u32 = 8;
    const NV_ENC_PARAMS_RC_CONSTQP: u32 = 0;

    const NV_ENC_CAPS_WIDTH_MAX: u32 = 16;
    const NV_ENC_CAPS_HEIGHT_MAX: u32 = 17;
    const NV_ENC_CAPS_WIDTH_MIN: u32 = 45;
    const NV_ENC_CAPS_HEIGHT_MIN: u32 = 46;

    const H264_REPEAT_SPS_PPS_BIT: u32 = 1 << 12;
    const HEVC_REPEAT_SPS_PPS_BIT: u32 = 1 << 7;
    const HEVC_CHROMA_FORMAT_IDC_SHIFT: u32 = 9;
    const HEVC_CHROMA_FORMAT_IDC_MASK: u32 = 0x3 << HEVC_CHROMA_FORMAT_IDC_SHIFT;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const NV_ENC_CODEC_H264_GUID: Guid = Guid {
        data1: 0x6bc8_2762,
        data2: 0x4e63,
        data3: 0x4ca4,
        data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
    };

    const NV_ENC_CODEC_HEVC_GUID: Guid = Guid {
        data1: 0x790c_dc88,
        data2: 0x4522,
        data3: 0x4d7b,
        data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
    };

    const NV_ENC_PRESET_P4_GUID: Guid = Guid {
        data1: 0x90a7_b826,
        data2: 0xdf06,
        data3: 0x4862,
        data4: [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
    };

    const NV_ENC_H264_PROFILE_MAIN_GUID: Guid = Guid {
        data1: 0x60b5_c1d4,
        data2: 0x67fe,
        data3: 0x4790,
        data4: [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d],
    };

    const NV_ENC_HEVC_PROFILE_MAIN_GUID: Guid = Guid {
        data1: 0xb514_c39a,
        data2: 0xb55b,
        data3: 0x40fa,
        data4: [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
    };

    // `NV_ENC_CODEC_AV1_GUID` (Ada / Video Codec SDK >= 12.0).
    const NV_ENC_CODEC_AV1_GUID: Guid = Guid {
        data1: 0x0a35_2289,
        data2: 0x0aa7,
        data3: 0x4759,
        data4: [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54],
    };

    const NV_ENC_AV1_PROFILE_MAIN_GUID: Guid = Guid {
        data1: 0x5f2a_39f5,
        data2: 0xf14e,
        data3: 0x4f95,
        data4: [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97],
    };

    // `NV_ENC_CONFIG_AV1` byte offsets inside `NV_ENC_CONFIG::encodeCodecConfig`:
    // `level`(0) `tier`(4) `minPartSize`(8) `maxPartSize`(12) bitfield word (16) `idrPeriod`(20).
    const AV1_FLAGS_OFFSET: usize = 16;
    const AV1_IDR_PERIOD_OFFSET: usize = 20;
    const AV1_OUTPUT_ANNEXB_BIT: u32 = 1 << 0;
    const AV1_DISABLE_SEQ_HDR_BIT: u32 = 1 << 4;
    const AV1_REPEAT_SEQ_HDR_BIT: u32 = 1 << 5;
    const AV1_CHROMA_FORMAT_IDC_SHIFT: u32 = 7;
    const AV1_CHROMA_FORMAT_IDC_MASK: u32 = 0x3 << AV1_CHROMA_FORMAT_IDC_SHIFT;

    type FnNvEncGetEncodeGuidCount = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
    type FnNvEncGetEncodeGuids = unsafe extern "C" fn(*mut c_void, *mut Guid, u32, *mut u32) -> i32;
    type FnNvEncGetEncodeProfileGuidCount =
        unsafe extern "C" fn(*mut c_void, Guid, *mut u32) -> i32;
    type FnNvEncGetEncodeProfileGuids =
        unsafe extern "C" fn(*mut c_void, Guid, *mut Guid, u32, *mut u32) -> i32;
    type FnNvEncGetEncodeCaps =
        unsafe extern "C" fn(*mut c_void, Guid, *mut NvEncCapsParam, *mut c_int) -> i32;
    type FnNvEncInitializeEncoder =
        unsafe extern "C" fn(*mut c_void, *mut NvEncInitializeParams) -> i32;
    type FnNvEncCreateInputBuffer =
        unsafe extern "C" fn(*mut c_void, *mut NvEncCreateInputBuffer) -> i32;
    type FnNvEncDestroyInputBuffer = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnNvEncCreateBitstreamBuffer =
        unsafe extern "C" fn(*mut c_void, *mut NvEncCreateBitstreamBuffer) -> i32;
    type FnNvEncDestroyBitstreamBuffer = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnNvEncEncodePicture = unsafe extern "C" fn(*mut c_void, *mut NvEncPicParams) -> i32;
    type FnNvEncLockBitstream = unsafe extern "C" fn(*mut c_void, *mut NvEncLockBitstream) -> i32;
    type FnNvEncUnlockBitstream = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnNvEncLockInputBuffer =
        unsafe extern "C" fn(*mut c_void, *mut NvEncLockInputBuffer) -> i32;
    type FnNvEncUnlockInputBuffer = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
    type FnNvEncDestroyEncoder = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnNvEncOpenEncodeSessionEx =
        unsafe extern "C" fn(*mut NvEncOpenEncodeSessionExParams, *mut *mut c_void) -> i32;
    type FnNvEncGetLastErrorString = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type FnNvEncGetEncodePresetConfigEx =
        unsafe extern "C" fn(*mut c_void, Guid, Guid, u32, *mut NvEncPresetConfig) -> i32;

    #[repr(C)]
    struct NvEncodeApiFunctionList {
        version: u32,
        reserved: u32,
        nv_enc_open_encode_session: *mut c_void,
        nv_enc_get_encode_guid_count: Option<FnNvEncGetEncodeGuidCount>,
        nv_enc_get_encode_profile_guid_count: Option<FnNvEncGetEncodeProfileGuidCount>,
        nv_enc_get_encode_profile_guids: Option<FnNvEncGetEncodeProfileGuids>,
        nv_enc_get_encode_guids: Option<FnNvEncGetEncodeGuids>,
        nv_enc_get_input_format_count: *mut c_void,
        nv_enc_get_input_formats: *mut c_void,
        nv_enc_get_encode_caps: Option<FnNvEncGetEncodeCaps>,
        nv_enc_get_encode_preset_count: *mut c_void,
        nv_enc_get_encode_preset_guids: *mut c_void,
        nv_enc_get_encode_preset_config: *mut c_void,
        nv_enc_initialize_encoder: Option<FnNvEncInitializeEncoder>,
        nv_enc_create_input_buffer: Option<FnNvEncCreateInputBuffer>,
        nv_enc_destroy_input_buffer: Option<FnNvEncDestroyInputBuffer>,
        nv_enc_create_bitstream_buffer: Option<FnNvEncCreateBitstreamBuffer>,
        nv_enc_destroy_bitstream_buffer: Option<FnNvEncDestroyBitstreamBuffer>,
        nv_enc_encode_picture: Option<FnNvEncEncodePicture>,
        nv_enc_lock_bitstream: Option<FnNvEncLockBitstream>,
        nv_enc_unlock_bitstream: Option<FnNvEncUnlockBitstream>,
        nv_enc_lock_input_buffer: Option<FnNvEncLockInputBuffer>,
        nv_enc_unlock_input_buffer: Option<FnNvEncUnlockInputBuffer>,
        nv_enc_get_encode_stats: *mut c_void,
        nv_enc_get_sequence_params: *mut c_void,
        nv_enc_register_async_event: *mut c_void,
        nv_enc_unregister_async_event: *mut c_void,
        nv_enc_map_input_resource: *mut c_void,
        nv_enc_unmap_input_resource: *mut c_void,
        nv_enc_destroy_encoder: Option<FnNvEncDestroyEncoder>,
        nv_enc_invalidate_ref_frames: *mut c_void,
        nv_enc_open_encode_session_ex: Option<FnNvEncOpenEncodeSessionEx>,
        nv_enc_register_resource: *mut c_void,
        nv_enc_unregister_resource: *mut c_void,
        nv_enc_reconfigure_encoder: *mut c_void,
        reserved1: *mut c_void,
        nv_enc_create_mv_buffer: *mut c_void,
        nv_enc_destroy_mv_buffer: *mut c_void,
        nv_enc_run_motion_estimation_only: *mut c_void,
        nv_enc_get_last_error_string: Option<FnNvEncGetLastErrorString>,
        nv_enc_set_io_cuda_streams: *mut c_void,
        nv_enc_get_encode_preset_config_ex: Option<FnNvEncGetEncodePresetConfigEx>,
        nv_enc_get_sequence_param_ex: *mut c_void,
        nv_enc_restore_encoder_state: *mut c_void,
        nv_enc_lookahead_picture: *mut c_void,
        reserved2: [*mut c_void; 275],
    }

    impl NvEncodeApiFunctionList {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for `u32`, raw pointers, and `Option<fn>`.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncOpenEncodeSessionExParams {
        version: u32,
        device_type: u32,
        device: *mut c_void,
        reserved: *mut c_void,
        api_version: u32,
        _pad: [u8; 1552 - 28],
    }

    impl NvEncOpenEncodeSessionExParams {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte padding fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C)]
    struct NvEncCapsParam {
        version: u32,
        caps_to_query: u32,
        reserved: [u32; 62],
    }

    impl NvEncCapsParam {
        fn new(caps_to_query: u32) -> Self {
            Self {
                version: NV_ENC_CAPS_PARAM_VER,
                caps_to_query,
                reserved: [0; 62],
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NvEncQp {
        qp_inter_p: u32,
        qp_inter_b: u32,
        qp_intra: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NvEncRcParams {
        version: u32,
        rate_control_mode: u32,
        const_qp: NvEncQp,
        average_bit_rate: u32,
        max_bit_rate: u32,
        _tail: [u8; 128 - 28],
    }

    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    struct NvEncConfig {
        version: u32,
        profile_guid: Guid,
        gop_length: u32,
        frame_interval_p: i32,
        mono_chrome_encoding: u32,
        frame_field_mode: u32,
        mv_precision: u32,
        rc_params: NvEncRcParams,
        encode_codec_config: [u8; 1792],
        _tail: [u8; 3584 - 168 - 1792],
    }

    impl NvEncConfig {
        fn read_codec_u32(&self, byte_offset: usize) -> u32 {
            u32::from_ne_bytes([
                self.encode_codec_config[byte_offset],
                self.encode_codec_config[byte_offset + 1],
                self.encode_codec_config[byte_offset + 2],
                self.encode_codec_config[byte_offset + 3],
            ])
        }

        fn write_codec_u32(&mut self, byte_offset: usize, value: u32) {
            self.encode_codec_config[byte_offset..byte_offset + 4]
                .copy_from_slice(&value.to_ne_bytes());
        }
    }

    #[repr(C, align(8))]
    struct NvEncPresetConfig {
        version: u32,
        _pad0: u32,
        preset_cfg: NvEncConfig,
        _tail: [u8; 5128 - 8 - 3584],
    }

    impl NvEncPresetConfig {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncInitializeParams {
        version: u32,
        encode_guid: Guid,
        preset_guid: Guid,
        encode_width: u32,
        encode_height: u32,
        dar_width: u32,
        dar_height: u32,
        frame_rate_num: u32,
        frame_rate_den: u32,
        enable_encode_async: u32,
        enable_ptd_and_flags: u32,
        _before_encode_config: [u8; 88 - 68],
        encode_config: *mut NvEncConfig,
        max_encode_width: u32,
        max_encode_height: u32,
        _before_tuning: [u8; 136 - 104],
        tuning_info: u32,
        buffer_format: u32,
        _tail: [u8; 1800 - 144],
    }

    impl NvEncInitializeParams {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncCreateInputBuffer {
        version: u32,
        width: u32,
        height: u32,
        memory_heap: u32,
        buffer_fmt: u32,
        reserved: u32,
        input_buffer: *mut c_void,
        _tail: [u8; 776 - 32],
    }

    impl NvEncCreateInputBuffer {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncLockInputBuffer {
        version: u32,
        flags: u32,
        input_buffer: *mut c_void,
        buffer_data_ptr: *mut c_void,
        pitch: u32,
        _tail: [u8; 1544 - 28],
    }

    impl NvEncLockInputBuffer {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncCreateBitstreamBuffer {
        version: u32,
        size: u32,
        memory_heap: u32,
        reserved: u32,
        bitstream_buffer: *mut c_void,
        _tail: [u8; 776 - 24],
    }

    impl NvEncCreateBitstreamBuffer {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncPicParams {
        version: u32,
        input_width: u32,
        input_height: u32,
        input_pitch: u32,
        encode_pic_flags: u32,
        frame_idx: u32,
        input_time_stamp: u64,
        input_duration: u64,
        input_buffer: *mut c_void,
        output_bitstream: *mut c_void,
        completion_event: *mut c_void,
        buffer_fmt: u32,
        picture_struct: u32,
        picture_type: u32,
        _tail: [u8; 3360 - 76],
    }

    impl NvEncPicParams {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C, align(8))]
    struct NvEncLockBitstream {
        version: u32,
        flags: u32,
        output_bitstream: *mut c_void,
        _before_frame_idx: [u8; 24 - 16],
        frame_idx: u32,
        hw_encode_status: u32,
        num_slices: u32,
        bitstream_size_in_bytes: u32,
        output_time_stamp: u64,
        output_duration: u64,
        bitstream_buffer_ptr: *mut c_void,
        picture_type: u32,
        _tail: [u8; 1544 - 68],
    }

    impl NvEncLockBitstream {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer, pointer, and byte-array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    // Compile-time ABI layout verification against NVIDIA Video Codec SDK 13.0 headers.
    const _: () = {
        assert!(size_of::<Guid>() == 16);
        assert!(size_of::<NvEncodeApiFunctionList>() == 2552);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guid_count) == 16);
        assert!(
            offset_of!(
                NvEncodeApiFunctionList,
                nv_enc_get_encode_profile_guid_count
            ) == 24
        );
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_profile_guids) == 32);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guids) == 40);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_caps) == 64);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_initialize_encoder) == 96);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_create_input_buffer) == 104);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_input_buffer) == 112);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_create_bitstream_buffer) == 120);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_bitstream_buffer) == 128);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_encode_picture) == 136);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_lock_bitstream) == 144);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unlock_bitstream) == 152);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_lock_input_buffer) == 160);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_unlock_input_buffer) == 168);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_encoder) == 224);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_open_encode_session_ex) == 240);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_last_error_string) == 304);
        assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_preset_config_ex) == 320);

        assert!(size_of::<NvEncOpenEncodeSessionExParams>() == 1552);
        assert!(offset_of!(NvEncOpenEncodeSessionExParams, device_type) == 4);
        assert!(offset_of!(NvEncOpenEncodeSessionExParams, device) == 8);
        assert!(offset_of!(NvEncOpenEncodeSessionExParams, api_version) == 24);

        assert!(size_of::<NvEncCapsParam>() == 256);
        assert!(offset_of!(NvEncCapsParam, caps_to_query) == 4);

        assert!(size_of::<NvEncRcParams>() == 128);
        assert!(offset_of!(NvEncRcParams, rate_control_mode) == 4);
        assert!(offset_of!(NvEncRcParams, const_qp) == 8);

        assert!(size_of::<NvEncConfig>() == 3584);
        assert!(offset_of!(NvEncConfig, profile_guid) == 4);
        assert!(offset_of!(NvEncConfig, gop_length) == 20);
        assert!(offset_of!(NvEncConfig, frame_interval_p) == 24);
        assert!(offset_of!(NvEncConfig, rc_params) == 40);
        assert!(offset_of!(NvEncConfig, encode_codec_config) == 168);

        assert!(size_of::<NvEncPresetConfig>() == 5128);
        assert!(offset_of!(NvEncPresetConfig, preset_cfg) == 8);

        assert!(size_of::<NvEncInitializeParams>() == 1800);
        assert!(offset_of!(NvEncInitializeParams, encode_guid) == 4);
        assert!(offset_of!(NvEncInitializeParams, preset_guid) == 20);
        assert!(offset_of!(NvEncInitializeParams, encode_width) == 36);
        assert!(offset_of!(NvEncInitializeParams, encode_height) == 40);
        assert!(offset_of!(NvEncInitializeParams, enable_ptd_and_flags) == 64);
        assert!(offset_of!(NvEncInitializeParams, encode_config) == 88);
        assert!(offset_of!(NvEncInitializeParams, max_encode_width) == 96);
        assert!(offset_of!(NvEncInitializeParams, tuning_info) == 136);
        assert!(offset_of!(NvEncInitializeParams, buffer_format) == 140);

        assert!(size_of::<NvEncCreateInputBuffer>() == 776);
        assert!(offset_of!(NvEncCreateInputBuffer, buffer_fmt) == 16);
        assert!(offset_of!(NvEncCreateInputBuffer, input_buffer) == 24);

        assert!(size_of::<NvEncLockInputBuffer>() == 1544);
        assert!(offset_of!(NvEncLockInputBuffer, input_buffer) == 8);
        assert!(offset_of!(NvEncLockInputBuffer, buffer_data_ptr) == 16);
        assert!(offset_of!(NvEncLockInputBuffer, pitch) == 24);

        assert!(size_of::<NvEncCreateBitstreamBuffer>() == 776);
        assert!(offset_of!(NvEncCreateBitstreamBuffer, bitstream_buffer) == 16);

        assert!(size_of::<NvEncPicParams>() == 3360);
        assert!(offset_of!(NvEncPicParams, input_buffer) == 40);
        assert!(offset_of!(NvEncPicParams, output_bitstream) == 48);
        assert!(offset_of!(NvEncPicParams, buffer_fmt) == 64);
        assert!(offset_of!(NvEncPicParams, picture_struct) == 68);

        assert!(size_of::<NvEncLockBitstream>() == 1544);
        assert!(offset_of!(NvEncLockBitstream, output_bitstream) == 8);
        assert!(offset_of!(NvEncLockBitstream, frame_idx) == 24);
        assert!(offset_of!(NvEncLockBitstream, bitstream_size_in_bytes) == 36);
        assert!(offset_of!(NvEncLockBitstream, bitstream_buffer_ptr) == 56);
        assert!(offset_of!(NvEncLockBitstream, picture_type) == 64);
    };

    // -------------------------------------------------------------------------
    // CUVID (`cuvidGetDecoderCaps`) ABI definitions
    // -------------------------------------------------------------------------

    const CUDA_VIDEO_CODEC_H264: c_int = 4;
    const CUDA_VIDEO_CODEC_HEVC: c_int = 8;
    const CUDA_VIDEO_CODEC_VP9: c_int = 10;
    const CUDA_VIDEO_CODEC_AV1: c_int = 11;
    const CUDA_VIDEO_CHROMA_420: c_int = 1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CuvidDecodeCaps {
        e_codec_type: c_int,
        e_chroma_format: c_int,
        n_bit_depth_minus8: c_uint,
        reserved1: [c_uint; 3],
        b_is_supported: u8,
        n_num_nvdecs: u8,
        n_output_format_mask: u16,
        n_max_width: c_uint,
        n_max_height: c_uint,
        n_max_mb_count: c_uint,
        n_min_width: u16,
        n_min_height: u16,
        b_is_histogram_supported: u8,
        n_counter_bit_depth: u8,
        n_max_histogram_bins: u16,
        reserved3: [c_uint; 10],
    }

    impl CuvidDecodeCaps {
        fn new(codec: c_int) -> Self {
            Self {
                e_codec_type: codec,
                e_chroma_format: CUDA_VIDEO_CHROMA_420,
                n_bit_depth_minus8: 0,
                reserved1: [0; 3],
                b_is_supported: 0,
                n_num_nvdecs: 0,
                n_output_format_mask: 0,
                n_max_width: 0,
                n_max_height: 0,
                n_max_mb_count: 0,
                n_min_width: 0,
                n_min_height: 0,
                b_is_histogram_supported: 0,
                n_counter_bit_depth: 0,
                n_max_histogram_bins: 0,
                reserved3: [0; 10],
            }
        }
    }

    const _: () = {
        assert!(size_of::<CuvidDecodeCaps>() == 88);
        assert!(offset_of!(CuvidDecodeCaps, b_is_supported) == 24);
        assert!(offset_of!(CuvidDecodeCaps, n_max_width) == 28);
        assert!(offset_of!(CuvidDecodeCaps, n_max_height) == 32);
        assert!(offset_of!(CuvidDecodeCaps, n_min_width) == 40);
        assert!(offset_of!(CuvidDecodeCaps, n_min_height) == 42);
    };

    // -------------------------------------------------------------------------
    // VA-API (`vaQuerySurfaceAttributes`) ABI definitions
    // -------------------------------------------------------------------------

    const VA_STATUS_SUCCESS: c_int = 0;
    const VA_ENTRYPOINT_VLD: c_int = 1;
    const VA_PROFILE_H264_MAIN: c_int = 6;
    const VA_PROFILE_H264_HIGH: c_int = 7;
    const VA_PROFILE_HEVC_MAIN: c_int = 17;
    const VA_PROFILE_VP9_PROFILE0: c_int = 19;
    const VA_PROFILE_AV1_PROFILE0: c_int = 32;

    const VA_SURFACE_ATTRIB_MIN_WIDTH: c_int = 2;
    const VA_SURFACE_ATTRIB_MAX_WIDTH: c_int = 3;
    const VA_SURFACE_ATTRIB_MIN_HEIGHT: c_int = 4;
    const VA_SURFACE_ATTRIB_MAX_HEIGHT: c_int = 5;
    const VA_GENERIC_VALUE_TYPE_INTEGER: c_int = 1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    union VaGenericValueUnion {
        i: i32,
        f: f32,
        p: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaGenericValue {
        value_type: c_int,
        _pad: u32,
        value: VaGenericValueUnion,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaSurfaceAttrib {
        attrib_type: c_int,
        flags: u32,
        value: VaGenericValue,
    }

    impl VaSurfaceAttrib {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer/union fields.
            unsafe { core::mem::zeroed() }
        }
    }

    const _: () = {
        assert!(size_of::<VaGenericValue>() == 16);
        assert!(offset_of!(VaGenericValue, value) == 8);
        assert!(size_of::<VaSurfaceAttrib>() == 24);
        assert!(offset_of!(VaSurfaceAttrib, flags) == 4);
        assert!(offset_of!(VaSurfaceAttrib, value) == 8);
    };

    // -------------------------------------------------------------------------
    // RAII CUDA context wrapper
    // -------------------------------------------------------------------------

    struct CudaContext {
        _lib: DynLib,
        ctx: *mut c_void,
        destroy_fn: unsafe extern "C" fn(*mut c_void) -> c_int,
        gpu_name: String,
        driver_version: (i32, i32),
    }

    impl CudaContext {
        fn new() -> Result<Self, String> {
            let lib = DynLib::open_system_library("libcuda.so.1")
                .map_err(|e| format!("failed to load libcuda.so.1: {e}"))?;

            // SAFETY: Symbols match CUDA Driver API C ABI (`cuda.h`).
            let (
                cu_init,
                cu_dev_count,
                cu_dev_get,
                cu_dev_name,
                cu_drv_ver,
                cu_ctx_create,
                cu_ctx_destroy,
            ) = unsafe {
                (
                        lib.symbol_str::<unsafe extern "C" fn(c_uint) -> c_int>("cuInit")
                            .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut c_int) -> c_int>(
                            "cuDeviceGetCount",
                        )
                        .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut c_int, c_int) -> c_int>(
                            "cuDeviceGet",
                        )
                        .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut c_char, c_int, c_int) -> c_int>(
                            "cuDeviceGetName",
                        )
                        .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut c_int) -> c_int>(
                            "cuDriverGetVersion",
                        )
                        .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut *mut c_void, c_uint, c_int) -> c_int>(
                            "cuCtxCreate_v2",
                        )
                        .map_err(|e| e.to_string())?,
                        lib.symbol_str::<unsafe extern "C" fn(*mut c_void) -> c_int>(
                            "cuCtxDestroy_v2",
                        )
                        .map_err(|e| e.to_string())?,
                    )
            };

            // SAFETY: `cuInit(0)` initializes the CUDA driver API.
            let rc = unsafe { cu_init(0) };
            if rc != 0 {
                return Err(format!("cuInit(0) failed with CUDA error {rc}"));
            }

            let mut count: c_int = 0;
            // SAFETY: `count` is valid writable storage for `cuDeviceGetCount`.
            let rc = unsafe { cu_dev_count(&mut count) };
            if rc != 0 || count <= 0 {
                return Err(format!(
                    "no CUDA devices available (rc={rc}, count={count})"
                ));
            }

            let mut dev: c_int = 0;
            // SAFETY: Device ordinal 0 is in `0..count`.
            let rc = unsafe { cu_dev_get(&mut dev, 0) };
            if rc != 0 {
                return Err(format!("cuDeviceGet(0) failed with CUDA error {rc}"));
            }

            let mut name_buf = [0_u8; 256];
            // SAFETY: `name_buf` provides 256 writable bytes for the NUL-terminated device name.
            let rc =
                unsafe { cu_dev_name(name_buf.as_mut_ptr().cast(), name_buf.len() as c_int, dev) };
            let gpu_name = if rc == 0 {
                let nul = name_buf
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(name_buf.len());
                String::from_utf8_lossy(&name_buf[..nul]).trim().to_string()
            } else {
                "unknown NVIDIA GPU".to_string()
            };

            let mut drv_ver: c_int = 0;
            // SAFETY: `drv_ver` is valid writable storage for `cuDriverGetVersion`.
            let _ = unsafe { cu_drv_ver(&mut drv_ver) };
            let driver_version = (drv_ver / 1000, (drv_ver % 1000) / 10);

            let mut ctx: *mut c_void = core::ptr::null_mut();
            // SAFETY: Creates a CUDA context on device 0 and makes it current on this thread.
            let rc = unsafe { cu_ctx_create(&mut ctx, 0, dev) };
            if rc != 0 || ctx.is_null() {
                return Err(format!("cuCtxCreate_v2 failed with CUDA error {rc}"));
            }

            Ok(Self {
                _lib: lib,
                ctx,
                destroy_fn: cu_ctx_destroy,
                gpu_name,
                driver_version,
            })
        }

        fn raw(&self) -> *mut c_void {
            self.ctx
        }
    }

    impl Drop for CudaContext {
        fn drop(&mut self) {
            if !self.ctx.is_null() {
                // SAFETY: `self.ctx` was created by `cuCtxCreate_v2` and is owned exclusively here.
                unsafe {
                    let _ = (self.destroy_fn)(self.ctx);
                }
                self.ctx = core::ptr::null_mut();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Hardware capability records
    // -------------------------------------------------------------------------

    struct CodecCapRow {
        codec: &'static str,
        supported: bool,
        min_w: u32,
        min_h: u32,
        max_w: u32,
        max_h: u32,
    }

    struct VaApiReport {
        render_node: String,
        pci_ids: String,
        vendor: String,
        va_version: (i32, i32),
        caps: Vec<CodecCapRow>,
    }

    fn query_cuvid_decoder_caps(_cuda: &CudaContext) -> Result<Vec<CodecCapRow>, String> {
        let lib = DynLib::open_system_library("libnvcuvid.so.1")
            .map_err(|e| format!("failed to load libnvcuvid.so.1: {e}"))?;
        // SAFETY: Symbol matches `cuvidGetDecoderCaps(CUVIDDECODECAPS *)` in `cuviddec.h`.
        let get_caps: unsafe extern "C" fn(*mut CuvidDecodeCaps) -> c_int = unsafe {
            lib.symbol_str("cuvidGetDecoderCaps")
                .map_err(|e| format!("missing cuvidGetDecoderCaps: {e}"))?
        };

        let mut rows = Vec::new();
        for (label, codec_id) in [
            ("H.264", CUDA_VIDEO_CODEC_H264),
            ("HEVC", CUDA_VIDEO_CODEC_HEVC),
            ("VP9", CUDA_VIDEO_CODEC_VP9),
            ("AV1", CUDA_VIDEO_CODEC_AV1),
        ] {
            let mut caps = CuvidDecodeCaps::new(codec_id);
            // SAFETY: Valid initialized `CUVIDDECODECAPS` pointer with active CUDA context.
            let rc = unsafe { get_caps(&mut caps) };
            if rc != 0 {
                return Err(format!(
                    "cuvidGetDecoderCaps({label}) failed with CUDA error {rc}"
                ));
            }
            rows.push(CodecCapRow {
                codec: label,
                supported: caps.b_is_supported != 0,
                min_w: u32::from(caps.n_min_width),
                min_h: u32::from(caps.n_min_height),
                max_w: caps.n_max_width,
                max_h: caps.n_max_height,
            });
        }
        Ok(rows)
    }

    struct VaDisplayGuard<'a> {
        dpy: *mut c_void,
        terminate: unsafe extern "C" fn(*mut c_void) -> c_int,
        _file: &'a fs::File,
    }

    impl Drop for VaDisplayGuard<'_> {
        fn drop(&mut self) {
            if !self.dpy.is_null() {
                // SAFETY: `self.dpy` was initialized via `vaInitialize`.
                unsafe {
                    let _ = (self.terminate)(self.dpy);
                }
                self.dpy = core::ptr::null_mut();
            }
        }
    }

    fn query_vaapi_caps() -> Result<VaApiReport, String> {
        let libva = DynLib::open_system_library("libva.so.2")
            .map_err(|e| format!("failed to load libva.so.2: {e}"))?;
        let libva_drm = DynLib::open_system_library("libva-drm.so.2")
            .map_err(|e| format!("failed to load libva-drm.so.2: {e}"))?;

        // SAFETY: Function signatures match `va/va.h` and `va/va_drm.h`.
        let (
            va_get_display_drm,
            va_initialize,
            va_terminate,
            va_query_vendor_string,
            va_query_config_entrypoints,
            va_create_config,
            va_destroy_config,
            va_query_surface_attributes,
        ) = unsafe {
            (
                libva_drm
                    .symbol_str::<unsafe extern "C" fn(c_int) -> *mut c_void>("vaGetDisplayDRM")
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int>(
                        "vaInitialize",
                    )
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void) -> c_int>("vaTerminate")
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void) -> *const c_char>(
                        "vaQueryVendorString",
                    )
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int) -> c_int>(
                        "vaQueryConfigEntrypoints",
                    )
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_void, c_int, *mut u32) -> c_int>(
                        "vaCreateConfig",
                    )
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void, u32) -> c_int>(
                        "vaDestroyConfig",
                    )
                    .map_err(|e| e.to_string())?,
                libva
                    .symbol_str::<unsafe extern "C" fn(*mut c_void, u32, *mut VaSurfaceAttrib, *mut c_uint) -> c_int>(
                        "vaQuerySurfaceAttributes",
                    )
                    .map_err(|e| e.to_string())?,
            )
        };

        for idx in 128..=135 {
            let node_name = format!("renderD{idx}");
            let dev_path = format!("/dev/dri/{node_name}");
            let Ok(file) = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&dev_path)
                .or_else(|_| fs::File::open(&dev_path))
            else {
                continue;
            };

            // SAFETY: `file.as_raw_fd()` is an open DRM render node descriptor.
            let dpy = unsafe { va_get_display_drm(file.as_raw_fd()) };
            if dpy.is_null() {
                continue;
            }
            let mut major: c_int = 0;
            let mut minor: c_int = 0;
            // SAFETY: `dpy` is non-null from `vaGetDisplayDRM`; `major`/`minor` are writable.
            let status = unsafe { va_initialize(dpy, &mut major, &mut minor) };
            if status != VA_STATUS_SUCCESS {
                // SAFETY: Release uninitialized display handle.
                unsafe {
                    let _ = va_terminate(dpy);
                }
                continue;
            }
            let guard = VaDisplayGuard {
                dpy,
                terminate: va_terminate,
                _file: &file,
            };

            // SAFETY: `guard.dpy` is initialized; returns static NUL-terminated vendor string or null.
            let vendor_ptr = unsafe { va_query_vendor_string(guard.dpy) };
            let vendor = if vendor_ptr.is_null() {
                "unknown".to_string()
            } else {
                // SAFETY: Non-null vendor string from libva is NUL-terminated.
                unsafe { CStr::from_ptr(vendor_ptr) }
                    .to_string_lossy()
                    .trim()
                    .to_string()
            };

            let pci_vendor =
                fs::read_to_string(format!("/sys/class/drm/{node_name}/device/vendor"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
            let pci_device =
                fs::read_to_string(format!("/sys/class/drm/{node_name}/device/device"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
            let pci_ids = if !pci_vendor.is_empty() && !pci_device.is_empty() {
                format!("{pci_vendor}:{pci_device}")
            } else {
                "unknown".to_string()
            };

            let codec_profiles: &[(&str, &[c_int])] = &[
                ("H.264", &[VA_PROFILE_H264_MAIN, VA_PROFILE_H264_HIGH]),
                ("HEVC", &[VA_PROFILE_HEVC_MAIN]),
                ("VP9", &[VA_PROFILE_VP9_PROFILE0]),
                ("AV1", &[VA_PROFILE_AV1_PROFILE0]),
            ];

            let mut caps = Vec::new();
            for &(label, profiles) in codec_profiles {
                let mut found = None;
                for &profile in profiles {
                    let mut entrypoints = [0_i32; 32];
                    let mut num_ep: c_int = 0;
                    // SAFETY: `entrypoints` holds up to 32 `VAEntrypoint` values.
                    let rc = unsafe {
                        va_query_config_entrypoints(
                            guard.dpy,
                            profile,
                            entrypoints.as_mut_ptr(),
                            &mut num_ep,
                        )
                    };
                    if rc != VA_STATUS_SUCCESS || num_ep <= 0 {
                        continue;
                    }
                    let ep_count = (num_ep as usize).min(entrypoints.len());
                    if !entrypoints[..ep_count].contains(&VA_ENTRYPOINT_VLD) {
                        continue;
                    }

                    let mut cfg_id: u32 = 0;
                    // SAFETY: Creates temporary VLD config for querying surface attributes.
                    let rc = unsafe {
                        va_create_config(
                            guard.dpy,
                            profile,
                            VA_ENTRYPOINT_VLD,
                            core::ptr::null_mut(),
                            0,
                            &mut cfg_id,
                        )
                    };
                    if rc != VA_STATUS_SUCCESS {
                        continue;
                    }

                    let mut num_attrs: c_uint = 0;
                    // SAFETY: First query with null pointer retrieves required attribute count.
                    let rc1 = unsafe {
                        va_query_surface_attributes(
                            guard.dpy,
                            cfg_id,
                            core::ptr::null_mut(),
                            &mut num_attrs,
                        )
                    };
                    let mut min_w = 0_u32;
                    let mut min_h = 0_u32;
                    let mut max_w = 0_u32;
                    let mut max_h = 0_u32;
                    if rc1 == VA_STATUS_SUCCESS && num_attrs > 0 {
                        let mut attrs = vec![VaSurfaceAttrib::zeroed(); num_attrs as usize];
                        // SAFETY: `attrs` has length `num_attrs` writable `VASurfaceAttrib` slots.
                        let rc2 = unsafe {
                            va_query_surface_attributes(
                                guard.dpy,
                                cfg_id,
                                attrs.as_mut_ptr(),
                                &mut num_attrs,
                            )
                        };
                        if rc2 == VA_STATUS_SUCCESS {
                            for attr in attrs.iter().take(num_attrs as usize) {
                                if attr.value.value_type != VA_GENERIC_VALUE_TYPE_INTEGER {
                                    continue;
                                }
                                // SAFETY: `value_type == VA_GENERIC_VALUE_TYPE_INTEGER` selects `i`.
                                let val = unsafe { attr.value.value.i };
                                if val < 0 {
                                    continue;
                                }
                                match attr.attrib_type {
                                    VA_SURFACE_ATTRIB_MIN_WIDTH => min_w = val as u32,
                                    VA_SURFACE_ATTRIB_MAX_WIDTH => max_w = val as u32,
                                    VA_SURFACE_ATTRIB_MIN_HEIGHT => min_h = val as u32,
                                    VA_SURFACE_ATTRIB_MAX_HEIGHT => max_h = val as u32,
                                    _ => {}
                                }
                            }
                        }
                    }

                    // SAFETY: Destroys temporary `cfg_id` created above.
                    unsafe {
                        let _ = va_destroy_config(guard.dpy, cfg_id);
                    }
                    found = Some(CodecCapRow {
                        codec: label,
                        supported: true,
                        min_w,
                        min_h,
                        max_w,
                        max_h,
                    });
                    break;
                }
                caps.push(found.unwrap_or(CodecCapRow {
                    codec: label,
                    supported: false,
                    min_w: 0,
                    min_h: 0,
                    max_w: 0,
                    max_h: 0,
                }));
            }

            return Ok(VaApiReport {
                render_node: dev_path,
                pci_ids,
                vendor,
                va_version: (major, minor),
                caps,
            });
        }

        Err("no VA-API-capable DRM render node found under /dev/dri/renderD128..135".into())
    }

    // -------------------------------------------------------------------------
    // NVENC library, session, caps query, and encoder
    // -------------------------------------------------------------------------

    struct NvEncApi {
        _lib: DynLib,
        lib_path: String,
        max_api_version: (u32, u32),
        fns: NvEncodeApiFunctionList,
    }

    impl NvEncApi {
        fn load(explicit_path: &Path) -> Result<Self, String> {
            let lib = DynLib::open_path(explicit_path).map_err(|e| {
                format!(
                    "failed to load NVENC library at {}: {e}",
                    explicit_path.display()
                )
            })?;
            let lib_path = lib.path().display().to_string();

            // SAFETY: Symbols match `NvEncodeAPIGetMaxSupportedVersion` and `NvEncodeAPICreateInstance`
            // from NVIDIA Video Codec SDK `nvEncodeAPI.h`.
            let (get_max_ver, create_instance) = unsafe {
                (
                    lib.symbol_str::<unsafe extern "C" fn(*mut u32) -> i32>(
                        "NvEncodeAPIGetMaxSupportedVersion",
                    )
                    .map_err(|e| e.to_string())?,
                    lib.symbol_str::<unsafe extern "C" fn(*mut NvEncodeApiFunctionList) -> i32>(
                        "NvEncodeAPICreateInstance",
                    )
                    .map_err(|e| e.to_string())?,
                )
            };

            let mut raw_max_ver: u32 = 0;
            // SAFETY: `raw_max_ver` is valid writable storage for NVENC version query.
            let rc = unsafe { get_max_ver(&mut raw_max_ver) };
            if rc != NV_ENC_SUCCESS {
                return Err(format!(
                    "NvEncodeAPIGetMaxSupportedVersion failed with status {rc}"
                ));
            }
            let max_major = raw_max_ver >> 4;
            let max_minor = raw_max_ver & 0xF;
            let required_packed = (NVENCAPI_MAJOR_VERSION << 4) | NVENCAPI_MINOR_VERSION;
            if raw_max_ver < required_packed {
                return Err(format!(
                    "NVENC driver max supported API version {max_major}.{max_minor} is older than required {NVENCAPI_MAJOR_VERSION}.{NVENCAPI_MINOR_VERSION}"
                ));
            }

            let mut fns = NvEncodeApiFunctionList::zeroed();
            fns.version = NV_ENCODE_API_FUNCTION_LIST_VER;
            // SAFETY: `fns` matches `NV_ENCODE_API_FUNCTION_LIST` (2552 bytes, version 13.0).
            let rc = unsafe { create_instance(&mut fns) };
            if rc != NV_ENC_SUCCESS {
                return Err(format!("NvEncodeAPICreateInstance failed with status {rc}"));
            }

            Ok(Self {
                _lib: lib,
                lib_path,
                max_api_version: (max_major, max_minor),
                fns,
            })
        }

        fn open_session<'a>(&'a self, cuda: &CudaContext) -> Result<NvEncSession<'a>, String> {
            let open_fn = self.fns.nv_enc_open_encode_session_ex.ok_or_else(|| {
                "NVENC function list missing nvEncOpenEncodeSessionEx".to_string()
            })?;
            let destroy_fn = self
                .fns
                .nv_enc_destroy_encoder
                .ok_or_else(|| "NVENC function list missing nvEncDestroyEncoder".to_string())?;

            let mut params = NvEncOpenEncodeSessionExParams::zeroed();
            params.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
            params.device_type = NV_ENC_DEVICE_TYPE_CUDA;
            params.device = cuda.raw();
            params.api_version = NVENCAPI_VERSION;

            let mut encoder: *mut c_void = core::ptr::null_mut();
            // SAFETY: `params` is properly initialized for CUDA NVENC 13.0; `encoder` receives session handle.
            let rc = unsafe { open_fn(&mut params, &mut encoder) };
            if rc != NV_ENC_SUCCESS || encoder.is_null() {
                return Err(format!("nvEncOpenEncodeSessionEx failed with status {rc}"));
            }

            Ok(NvEncSession {
                api: self,
                encoder,
                destroy_fn,
            })
        }
    }

    struct NvEncSession<'a> {
        api: &'a NvEncApi,
        encoder: *mut c_void,
        destroy_fn: FnNvEncDestroyEncoder,
    }

    impl NvEncSession<'_> {
        fn last_error(&self) -> String {
            let Some(err_fn) = self.api.fns.nv_enc_get_last_error_string else {
                return String::new();
            };
            // SAFETY: `self.encoder` is an active NVENC session handle.
            let ptr = unsafe { err_fn(self.encoder) };
            if ptr.is_null() {
                String::new()
            } else {
                // SAFETY: Non-null NVENC error string is NUL-terminated.
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .trim()
                    .to_string()
            }
        }

        fn check(&self, op: &str, status: i32) -> Result<(), String> {
            if status == NV_ENC_SUCCESS {
                Ok(())
            } else {
                let detail = self.last_error();
                if detail.is_empty() {
                    Err(format!("{op} failed with NVENC status {status}"))
                } else {
                    Err(format!("{op} failed with NVENC status {status}: {detail}"))
                }
            }
        }

        fn query_cap(&self, codec_guid: Guid, cap: u32) -> Result<i32, String> {
            let caps_fn = self
                .api
                .fns
                .nv_enc_get_encode_caps
                .ok_or_else(|| "NVENC function list missing nvEncGetEncodeCaps".to_string())?;
            let mut param = NvEncCapsParam::new(cap);
            let mut val: c_int = 0;
            // SAFETY: Valid session handle, initialized `NV_ENC_CAPS_PARAM`, writable output `val`.
            let rc = unsafe { caps_fn(self.encoder, codec_guid, &mut param, &mut val) };
            self.check("nvEncGetEncodeCaps", rc)?;
            Ok(val)
        }

        /// Lists the codec GUIDs (`nvEncGetEncodeGUIDs`) or, with `Some(codec)`, that codec's
        /// profile GUIDs (`nvEncGetEncodeProfileGUIDs`) supported by this GPU.
        fn list_guids(&self, codec: Option<Guid>) -> Result<Vec<Guid>, String> {
            let fns = &self.api.fns;
            let mut count: u32 = 0;
            // SAFETY: Valid session handle and writable `count`.
            let rc = unsafe {
                match codec {
                    None => (fns
                        .nv_enc_get_encode_guid_count
                        .ok_or("missing nvEncGetEncodeGUIDCount")?)(
                        self.encoder, &mut count
                    ),
                    Some(c) => (fns
                        .nv_enc_get_encode_profile_guid_count
                        .ok_or("missing nvEncGetEncodeProfileGUIDCount")?)(
                        self.encoder,
                        c,
                        &mut count,
                    ),
                }
            };
            self.check("nvEncGetEncode(Profile)GUIDCount", rc)?;
            let mut guids = vec![Guid::default(); count as usize];
            let mut written: u32 = 0;
            // SAFETY: `guids` holds `count` writable GUIDs; `written` is writable.
            let rc = unsafe {
                match codec {
                    None => (fns
                        .nv_enc_get_encode_guids
                        .ok_or("missing nvEncGetEncodeGUIDs")?)(
                        self.encoder,
                        guids.as_mut_ptr(),
                        count,
                        &mut written,
                    ),
                    Some(c) => (fns
                        .nv_enc_get_encode_profile_guids
                        .ok_or("missing nvEncGetEncodeProfileGUIDs")?)(
                        self.encoder,
                        c,
                        guids.as_mut_ptr(),
                        count,
                        &mut written,
                    ),
                }
            };
            self.check("nvEncGetEncode(Profile)GUIDs", rc)?;
            guids.truncate(written.min(count) as usize);
            Ok(guids)
        }

        fn query_dimension_caps(
            &self,
            codec: &'static str,
            codec_guid: Guid,
        ) -> Result<CodecCapRow, String> {
            let min_w = self.query_cap(codec_guid, NV_ENC_CAPS_WIDTH_MIN)? as u32;
            let min_h = self.query_cap(codec_guid, NV_ENC_CAPS_HEIGHT_MIN)? as u32;
            let max_w = self.query_cap(codec_guid, NV_ENC_CAPS_WIDTH_MAX)? as u32;
            let max_h = self.query_cap(codec_guid, NV_ENC_CAPS_HEIGHT_MAX)? as u32;
            Ok(CodecCapRow {
                codec,
                supported: max_w > 0 && max_h > 0,
                min_w,
                min_h,
                max_w,
                max_h,
            })
        }
    }

    impl Drop for NvEncSession<'_> {
        fn drop(&mut self) {
            if !self.encoder.is_null() {
                // SAFETY: `self.encoder` was opened by `nvEncOpenEncodeSessionEx` and owns the session.
                unsafe {
                    let _ = (self.destroy_fn)(self.encoder);
                }
                self.encoder = core::ptr::null_mut();
            }
        }
    }

    struct NvEncInputBuf<'a> {
        encoder: *mut c_void,
        ptr: *mut c_void,
        destroy_fn: FnNvEncDestroyInputBuffer,
        _marker: core::marker::PhantomData<&'a NvEncSession<'a>>,
    }

    impl Drop for NvEncInputBuf<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: Destroys input buffer owned by `self` before session drop.
                unsafe {
                    let _ = (self.destroy_fn)(self.encoder, self.ptr);
                }
                self.ptr = core::ptr::null_mut();
            }
        }
    }

    struct NvEncOutputBuf<'a> {
        encoder: *mut c_void,
        ptr: *mut c_void,
        destroy_fn: FnNvEncDestroyBitstreamBuffer,
        _marker: core::marker::PhantomData<&'a NvEncSession<'a>>,
    }

    impl Drop for NvEncOutputBuf<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: Destroys bitstream buffer owned by `self` before session drop.
                unsafe {
                    let _ = (self.destroy_fn)(self.encoder, self.ptr);
                }
                self.ptr = core::ptr::null_mut();
            }
        }
    }

    #[derive(Clone, Copy)]
    enum NvEncCodec {
        H264,
        Hevc,
        Av1,
    }

    impl NvEncCodec {
        fn label(self) -> &'static str {
            match self {
                Self::H264 => "H.264",
                Self::Hevc => "HEVC",
                Self::Av1 => "AV1",
            }
        }

        fn codec_guid(self) -> Guid {
            match self {
                Self::H264 => NV_ENC_CODEC_H264_GUID,
                Self::Hevc => NV_ENC_CODEC_HEVC_GUID,
                Self::Av1 => NV_ENC_CODEC_AV1_GUID,
            }
        }

        fn profile_guid(self) -> Guid {
            match self {
                Self::H264 => NV_ENC_H264_PROFILE_MAIN_GUID,
                Self::Hevc => NV_ENC_HEVC_PROFILE_MAIN_GUID,
                Self::Av1 => NV_ENC_AV1_PROFILE_MAIN_GUID,
            }
        }
    }

    /// Copies planar 8-bit YUV 4:2:0 (`VideoFrame`) into a locked NV12 buffer with row stride `pitch`.
    unsafe fn write_frame_to_nv12(dst: *mut u8, pitch: usize, frame: &VideoFrame) {
        let w = frame.width as usize;
        let h = frame.height as usize;
        let cw = w / 2;
        let ch = h / 2;

        for row in 0..h {
            // SAFETY: Caller guarantees `dst` has at least `pitch * h * 3 / 2` writable bytes and `pitch >= w`.
            unsafe {
                let row_dst = dst.add(row * pitch);
                let row_src = frame.y.as_ptr().add(row * w);
                core::ptr::copy_nonoverlapping(row_src, row_dst, w);
            }
        }

        // SAFETY: UV plane begins immediately after `h` luma rows of stride `pitch`.
        let uv_base = unsafe { dst.add(h * pitch) };
        for crow in 0..ch {
            // SAFETY: Each chroma row writes `cw * 2 == w <= pitch` interleaved U/V bytes.
            let uv_row = unsafe { core::slice::from_raw_parts_mut(uv_base.add(crow * pitch), w) };
            let u_row = &frame.u[crow * cw..(crow + 1) * cw];
            let v_row = &frame.v[crow * cw..(crow + 1) * cw];
            for col in 0..cw {
                uv_row[col * 2] = u_row[col];
                uv_row[col * 2 + 1] = v_row[col];
            }
        }
    }

    fn encode_pattern_annexb(
        api: &NvEncApi,
        cuda: &CudaContext,
        codec: NvEncCodec,
        frames: &[VideoFrame],
    ) -> Result<Vec<u8>, String> {
        Ok(encode_pattern_packets(api, cuda, codec, frames)?.concat())
    }

    /// Encodes `frames` and returns one compressed packet per completed NVENC output buffer
    /// (one access unit / AV1 temporal unit per input frame, in decode order).
    fn encode_pattern_packets(
        api: &NvEncApi,
        cuda: &CudaContext,
        codec: NvEncCodec,
        frames: &[VideoFrame],
    ) -> Result<Vec<Vec<u8>>, String> {
        let session = api.open_session(cuda)?;

        let preset_fn = api
            .fns
            .nv_enc_get_encode_preset_config_ex
            .ok_or_else(|| "missing nvEncGetEncodePresetConfigEx".to_string())?;
        let init_fn = api
            .fns
            .nv_enc_initialize_encoder
            .ok_or_else(|| "missing nvEncInitializeEncoder".to_string())?;
        let create_in_fn = api
            .fns
            .nv_enc_create_input_buffer
            .ok_or_else(|| "missing nvEncCreateInputBuffer".to_string())?;
        let destroy_in_fn = api
            .fns
            .nv_enc_destroy_input_buffer
            .ok_or_else(|| "missing nvEncDestroyInputBuffer".to_string())?;
        let lock_in_fn = api
            .fns
            .nv_enc_lock_input_buffer
            .ok_or_else(|| "missing nvEncLockInputBuffer".to_string())?;
        let unlock_in_fn = api
            .fns
            .nv_enc_unlock_input_buffer
            .ok_or_else(|| "missing nvEncUnlockInputBuffer".to_string())?;
        let create_out_fn = api
            .fns
            .nv_enc_create_bitstream_buffer
            .ok_or_else(|| "missing nvEncCreateBitstreamBuffer".to_string())?;
        let destroy_out_fn = api
            .fns
            .nv_enc_destroy_bitstream_buffer
            .ok_or_else(|| "missing nvEncDestroyBitstreamBuffer".to_string())?;
        let encode_fn = api
            .fns
            .nv_enc_encode_picture
            .ok_or_else(|| "missing nvEncEncodePicture".to_string())?;
        let lock_out_fn = api
            .fns
            .nv_enc_lock_bitstream
            .ok_or_else(|| "missing nvEncLockBitstream".to_string())?;
        let unlock_out_fn = api
            .fns
            .nv_enc_unlock_bitstream
            .ok_or_else(|| "missing nvEncUnlockBitstream".to_string())?;

        let mut preset = NvEncPresetConfig::zeroed();
        preset.version = NV_ENC_PRESET_CONFIG_VER;
        preset.preset_cfg.version = NV_ENC_CONFIG_VER;
        // SAFETY: Populates baseline preset config for codec + P4 + high-quality tuning.
        let rc = unsafe {
            preset_fn(
                session.encoder,
                codec.codec_guid(),
                NV_ENC_PRESET_P4_GUID,
                NV_ENC_TUNING_INFO_HIGH_QUALITY,
                &mut preset,
            )
        };
        session.check("nvEncGetEncodePresetConfigEx", rc)?;

        let mut config = preset.preset_cfg;
        config.version = NV_ENC_CONFIG_VER;
        config.profile_guid = codec.profile_guid();
        config.gop_length = frames.len() as u32;
        // Zero B-frames (I-P-P-P) for monotonic display-order PTS and broad HW decoder coverage.
        config.frame_interval_p = 1;
        config.rc_params.rate_control_mode = NV_ENC_PARAMS_RC_CONSTQP;
        config.rc_params.const_qp = NvEncQp {
            qp_inter_p: CONST_QP,
            qp_inter_b: CONST_QP,
            qp_intra: CONST_QP,
        };
        match codec {
            NvEncCodec::H264 => {
                let flags = config.read_codec_u32(0) | H264_REPEAT_SPS_PPS_BIT;
                config.write_codec_u32(0, flags);
                config.write_codec_u32(8, frames.len() as u32);
            }
            NvEncCodec::Hevc => {
                let flags = (config.read_codec_u32(16) & !HEVC_CHROMA_FORMAT_IDC_MASK)
                    | HEVC_REPEAT_SPS_PPS_BIT
                    | (1 << HEVC_CHROMA_FORMAT_IDC_SHIFT);
                config.write_codec_u32(16, flags);
                config.write_codec_u32(20, frames.len() as u32);
            }
            NvEncCodec::Av1 => {
                // Low-overhead OBU stream (Section 5, not Annex B), sequence header present and
                // repeated on key frames, 4:2:0, and a single key frame per `frames.len()` GOP.
                let preset_flags = config.read_codec_u32(AV1_FLAGS_OFFSET);
                let flags = (preset_flags
                    & !(AV1_CHROMA_FORMAT_IDC_MASK
                        | AV1_OUTPUT_ANNEXB_BIT
                        | AV1_DISABLE_SEQ_HDR_BIT))
                    | AV1_REPEAT_SEQ_HDR_BIT
                    | (1 << AV1_CHROMA_FORMAT_IDC_SHIFT);
                config.write_codec_u32(AV1_FLAGS_OFFSET, flags);
                config.write_codec_u32(AV1_IDR_PERIOD_OFFSET, frames.len() as u32);
            }
        }

        let mut init_params = NvEncInitializeParams::zeroed();
        init_params.version = NV_ENC_INITIALIZE_PARAMS_VER;
        init_params.encode_guid = codec.codec_guid();
        init_params.preset_guid = NV_ENC_PRESET_P4_GUID;
        init_params.encode_width = WIDTH;
        init_params.encode_height = HEIGHT;
        init_params.dar_width = WIDTH;
        init_params.dar_height = HEIGHT;
        init_params.frame_rate_num = FPS;
        init_params.frame_rate_den = 1;
        init_params.enable_encode_async = 0;
        init_params.enable_ptd_and_flags = 1;
        init_params.encode_config = &mut config;
        init_params.max_encode_width = WIDTH;
        init_params.max_encode_height = HEIGHT;
        init_params.tuning_info = NV_ENC_TUNING_INFO_HIGH_QUALITY;
        init_params.buffer_format = NV_ENC_BUFFER_FORMAT_NV12;

        // SAFETY: `init_params` and its `encode_config` pointer remain valid across initialization.
        let rc = unsafe { init_fn(session.encoder, &mut init_params) };
        session.check("nvEncInitializeEncoder", rc)?;

        let mut input_bufs = Vec::with_capacity(frames.len());
        let mut output_bufs = Vec::with_capacity(frames.len());
        for _ in 0..frames.len() {
            let mut in_req = NvEncCreateInputBuffer::zeroed();
            in_req.version = NV_ENC_CREATE_INPUT_BUFFER_VER;
            in_req.width = WIDTH;
            in_req.height = HEIGHT;
            in_req.buffer_fmt = NV_ENC_BUFFER_FORMAT_NV12;
            // SAFETY: Allocates one NV12 input surface on the active NVENC session.
            let rc = unsafe { create_in_fn(session.encoder, &mut in_req) };
            session.check("nvEncCreateInputBuffer", rc)?;
            if in_req.input_buffer.is_null() {
                return Err("nvEncCreateInputBuffer returned null handle".into());
            }
            input_bufs.push(NvEncInputBuf {
                encoder: session.encoder,
                ptr: in_req.input_buffer,
                destroy_fn: destroy_in_fn,
                _marker: core::marker::PhantomData,
            });

            let mut out_req = NvEncCreateBitstreamBuffer::zeroed();
            out_req.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
            // SAFETY: Allocates one compressed bitstream output buffer on the active NVENC session.
            let rc = unsafe { create_out_fn(session.encoder, &mut out_req) };
            session.check("nvEncCreateBitstreamBuffer", rc)?;
            if out_req.bitstream_buffer.is_null() {
                return Err("nvEncCreateBitstreamBuffer returned null handle".into());
            }
            output_bufs.push(NvEncOutputBuf {
                encoder: session.encoder,
                ptr: out_req.bitstream_buffer,
                destroy_fn: destroy_out_fn,
                _marker: core::marker::PhantomData,
            });
        }

        let mut packets: Vec<Vec<u8>> = Vec::new();
        let mut pending_outputs: Vec<*mut c_void> = Vec::new();

        let drain_output =
            |out_ptr: *mut c_void, packets: &mut Vec<Vec<u8>>| -> Result<(), String> {
                let mut lock = NvEncLockBitstream::zeroed();
                lock.version = NV_ENC_LOCK_BITSTREAM_VER;
                lock.output_bitstream = out_ptr;
                // SAFETY: Locks completed output bitstream buffer for CPU readback.
                let rc = unsafe { lock_out_fn(session.encoder, &mut lock) };
                session.check("nvEncLockBitstream", rc)?;
                if lock.bitstream_size_in_bytes > 0 && !lock.bitstream_buffer_ptr.is_null() {
                    // SAFETY: Locked bitstream pointer is valid for `bitstream_size_in_bytes` until unlock.
                    let slice = unsafe {
                        core::slice::from_raw_parts(
                            lock.bitstream_buffer_ptr.cast::<u8>(),
                            lock.bitstream_size_in_bytes as usize,
                        )
                    };
                    packets.push(slice.to_vec());
                }
                // SAFETY: Unlocks previously locked bitstream buffer.
                let rc = unsafe { unlock_out_fn(session.encoder, out_ptr) };
                session.check("nvEncUnlockBitstream", rc)?;
                Ok(())
            };

        for (idx, frame) in frames.iter().enumerate() {
            let mut lock_in = NvEncLockInputBuffer::zeroed();
            lock_in.version = NV_ENC_LOCK_INPUT_BUFFER_VER;
            lock_in.input_buffer = input_bufs[idx].ptr;
            // SAFETY: Locks input surface `input_bufs[idx]` for CPU NV12 upload.
            let rc = unsafe { lock_in_fn(session.encoder, &mut lock_in) };
            session.check("nvEncLockInputBuffer", rc)?;
            let pitch = lock_in.pitch as usize;
            if lock_in.buffer_data_ptr.is_null() || pitch < WIDTH as usize {
                // SAFETY: Always unlock input surface on validation error.
                unsafe {
                    let _ = unlock_in_fn(session.encoder, input_bufs[idx].ptr);
                }
                return Err(format!(
                    "nvEncLockInputBuffer returned invalid pointer/pitch (pitch={pitch})"
                ));
            }
            // SAFETY: `buffer_data_ptr` is a valid locked NV12 buffer of `HEIGHT * 3 / 2` rows with stride `pitch`.
            unsafe {
                write_frame_to_nv12(lock_in.buffer_data_ptr.cast::<u8>(), pitch, frame);
            }
            // SAFETY: Unlocks input surface before handing it to `nvEncEncodePicture`.
            let rc = unsafe { unlock_in_fn(session.encoder, input_bufs[idx].ptr) };
            session.check("nvEncUnlockInputBuffer", rc)?;

            let mut pic = NvEncPicParams::zeroed();
            pic.version = NV_ENC_PIC_PARAMS_VER;
            pic.input_width = WIDTH;
            pic.input_height = HEIGHT;
            pic.input_pitch = lock_in.pitch;
            pic.encode_pic_flags = if idx == 0 {
                NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
            } else {
                0
            };
            pic.frame_idx = idx as u32;
            pic.input_time_stamp = idx as u64;
            pic.input_duration = 1;
            pic.input_buffer = input_bufs[idx].ptr;
            pic.output_bitstream = output_bufs[idx].ptr;
            pic.buffer_fmt = NV_ENC_BUFFER_FORMAT_NV12;
            pic.picture_struct = NV_ENC_PIC_STRUCT_FRAME;

            // SAFETY: `pic` references valid input/output handles owned by this function.
            let rc = unsafe { encode_fn(session.encoder, &mut pic) };
            pending_outputs.push(output_bufs[idx].ptr);
            if rc == NV_ENC_SUCCESS {
                for out_ptr in pending_outputs.drain(..) {
                    drain_output(out_ptr, &mut packets)?;
                }
            } else if rc == NV_ENC_ERR_NEED_MORE_INPUT {
                continue;
            } else {
                session.check("nvEncEncodePicture", rc)?;
            }
        }

        // Flush EOS so any buffered frames are finalized.
        let mut eos = NvEncPicParams::zeroed();
        eos.version = NV_ENC_PIC_PARAMS_VER;
        eos.encode_pic_flags = NV_ENC_PIC_FLAG_EOS;
        // SAFETY: EOS notification with no input/output buffers flushes the encoder pipeline.
        let rc = unsafe { encode_fn(session.encoder, &mut eos) };
        session.check("nvEncEncodePicture(EOS)", rc)?;
        for out_ptr in pending_outputs.drain(..) {
            drain_output(out_ptr, &mut packets)?;
        }

        if packets.is_empty() {
            return Err(format!(
                "NVENC {} encode produced empty bitstream",
                codec.label()
            ));
        }
        Ok(packets)
    }

    fn mux_annexb_to_mp4(
        ffmpeg_exe: &Path,
        input_format: &str,
        input_path: &Path,
        output_path: &Path,
        extra_args: &[&str],
    ) -> Result<(), String> {
        let mut cmd = Command::new(ffmpeg_exe);
        cmd.args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-fflags",
            "+genpts",
            "-r",
            &FPS.to_string(),
            "-f",
            input_format,
            "-i",
        ])
        .arg(input_path)
        .args(["-c:v", "copy"])
        .args(extra_args)
        .args(["-movflags", "+faststart"])
        .arg(output_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let out = cmd
            .output()
            .map_err(|e| format!("failed to run bundled ffmpeg for muxing: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "bundled ffmpeg -c:v copy failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    fn detect_host_os() -> String {
        let pretty = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                    .map(|val| val.trim_matches('"').to_string())
            })
            .unwrap_or_else(|| "Linux".to_string());
        let kernel = Command::new("uname")
            .args(["-sr"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if kernel.is_empty() {
            pretty
        } else {
            format!("{pretty} ({kernel})")
        }
    }

    fn detect_nvidia_driver_version(nvenc_canonical_path: &str) -> String {
        if let Ok(ver) = fs::read_to_string("/sys/module/nvidia/version") {
            let trimmed = ver.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some((_, suffix)) = nvenc_canonical_path.rsplit_once(".so.") {
            return suffix.to_string();
        }
        "unknown".to_string()
    }

    struct FixtureEntry {
        filename: &'static str,
        format: &'static str,
        size: usize,
        sha256: String,
    }

    struct ProvenanceReport<'a> {
        host_os: &'a str,
        gpu_name: &'a str,
        nvidia_driver: &'a str,
        cuda_driver_ver: (i32, i32),
        nvenc_api: &'a NvEncApi,
        cuvid_caps: &'a [CodecCapRow],
        nvenc_caps: &'a [CodecCapRow],
        vaapi: &'a VaApiReport,
        fixtures: &'a [FixtureEntry],
    }

    fn write_provenance(out_dir: &Path, report: &ProvenanceReport<'_>) -> Result<(), String> {
        let mut md = String::new();
        let _ = writeln!(md, "# Codec Test Fixtures Provenance\n");
        let _ = writeln!(
            md,
            "All fixtures in this directory are first-party, synthetic, Broadsword-authored media\n\
             generated locally from `mediaio::pattern::generate_yuv420_frame(256, 256, i)`\n\
             (zero third-party media).\n"
        );
        let _ = writeln!(md, "## License & Patent Status\n");
        let _ = writeln!(
            md,
            "The fixture content is first-party, synthetic, and Broadsword-authored; the outbound\n\
             license for the fixtures is not yet chosen (Lazlo's decision, pending). The `.h264`,\n\
             `.h265`, `.mp4`, and `_hevc.mp4` files are H.264 and HEVC bitstreams — patent-encumbered\n\
             formats covered by patent pools (e.g. Via LA / Access Advance) — encoded locally by\n\
             NVIDIA NVENC from the installed driver. These fixtures are kept for decode testing only.\n\
             Bundled LGPL FFmpeg was only used to repackage the bitstreams (`-c:v copy`), never to\n\
             encode, and no GPL code is involved.\n"
        );

        let _ = writeln!(md, "## WP-F1 Video Fixtures (Linux NVENC)\n");
        let _ = writeln!(
            md,
            "- **Generator command:** `cargo run -p mediaio --example gen_codec_fixtures -- --video`"
        );
        let _ = writeln!(md, "- **Host OS:** {}", report.host_os);
        let _ = writeln!(md, "- **GPU:** {}", report.gpu_name);
        let _ = writeln!(
            md,
            "- **NVIDIA driver:** `{}` (CUDA driver API {}.{}, NVENC max API {}.{})",
            report.nvidia_driver,
            report.cuda_driver_ver.0,
            report.cuda_driver_ver.1,
            report.nvenc_api.max_api_version.0,
            report.nvenc_api.max_api_version.1
        );
        let _ = writeln!(
            md,
            "- **NVENC library (`DynLib::open_path`):** `{}`",
            report.nvenc_api.lib_path
        );
        let _ = writeln!(
            md,
            "- **Encoder settings:** NVENC Preset `P4`, `HIGH_QUALITY` tuning, ConstQP `{CONST_QP}`, \
             Main profile (8-bit 4:2:0 NV12), `gopLength={FRAME_COUNT}`, `frameIntervalP=1` (no B-frames), \
             `{FPS}` fps, MP4 muxing via bundled LGPL `ffmpeg -c:v copy` only."
        );
        let _ = writeln!(
            md,
            "- **VA-API probe device:** `{}` (PCI `{}`), vendor `{}`, VA-API {}.{}\n",
            report.vaapi.render_node,
            report.vaapi.pci_ids,
            report.vaapi.vendor,
            report.vaapi.va_version.0,
            report.vaapi.va_version.1
        );

        let _ = writeln!(md, "### Hardware Capability Caps (Live-Queried)\n");
        let _ = writeln!(
            md,
            "Fixture dimensions are sized to **`{WIDTH}x{HEIGHT}`** (16-px aligned, clearing every\n\
             decoder/encoder minimum below and `mediaio::pattern::read_index`'s `162x66` minimum).\n"
        );

        let _ = writeln!(md, "#### NVDEC (`cuvidGetDecoderCaps`, 8-bit 4:2:0)\n");
        let _ = writeln!(
            md,
            "| Codec | Supported | `nMinWidth` | `nMinHeight` | `nMaxWidth` | `nMaxHeight` |"
        );
        let _ = writeln!(md, "|---|---|---:|---:|---:|---:|");
        for row in report.cuvid_caps {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} |",
                row.codec,
                if row.supported { "yes" } else { "no" },
                row.min_w,
                row.min_h,
                row.max_w,
                row.max_h
            );
        }
        let _ = writeln!(md);

        let _ = writeln!(md, "#### NVENC (`NvEncGetEncodeCaps`)\n");
        let _ = writeln!(
            md,
            "| Codec | Supported | `NV_ENC_CAPS_WIDTH_MIN` | `NV_ENC_CAPS_HEIGHT_MIN` | `NV_ENC_CAPS_WIDTH_MAX` | `NV_ENC_CAPS_HEIGHT_MAX` |"
        );
        let _ = writeln!(md, "|---|---|---:|---:|---:|---:|");
        for row in report.nvenc_caps {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} |",
                row.codec,
                if row.supported { "yes" } else { "no" },
                row.min_w,
                row.min_h,
                row.max_w,
                row.max_h
            );
        }
        let _ = writeln!(md);

        let _ = writeln!(
            md,
            "#### VA-API (`vaQuerySurfaceAttributes` on `{}`)\n",
            report.vaapi.render_node
        );
        let _ = writeln!(
            md,
            "| Codec | Supported | `VASurfaceAttribMinWidth` | `VASurfaceAttribMinHeight` | `VASurfaceAttribMaxWidth` | `VASurfaceAttribMaxHeight` |"
        );
        let _ = writeln!(md, "|---|---|---:|---:|---:|---:|");
        for row in &report.vaapi.caps {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} |",
                row.codec,
                if row.supported { "yes" } else { "no" },
                row.min_w,
                row.min_h,
                row.max_w,
                row.max_h
            );
        }
        let _ = writeln!(md);

        let _ = writeln!(md, "### Generated Files & SHA-256 Checksums\n");
        let _ = writeln!(
            md,
            "| File | Format | Dimensions | Frames | Size (bytes) | SHA-256 |"
        );
        let _ = writeln!(md, "|---|---|---|---:|---:|---|");
        for entry in report.fixtures {
            let _ = writeln!(
                md,
                "| `{}` | {} | {}x{} | {} | {} | `{}` |",
                entry.filename, entry.format, WIDTH, HEIGHT, FRAME_COUNT, entry.size, entry.sha256
            );
        }
        let _ = writeln!(md);

        let _ = writeln!(md, "## WP-F2 Audio Fixtures (Windows Media Foundation)\n");
        let _ = writeln!(
            md,
            "_Pending WP-F2 on Lazlo's designated Windows 10/11 host: `sine_48khz_05s.mp4` and \
             `sine_48khz_05s.adts` generated via `cargo run -p mediaio --example gen_codec_fixtures -- --audio`._"
        );

        let prov_path = out_dir.join("PROVENANCE.md");
        // Preserve a previously generated `--av1` section verbatim.
        if let Ok(existing) = fs::read_to_string(&prov_path)
            && let Some((start, end)) = av1_section_range(&existing)
        {
            md = upsert_av1_section(&md, &existing[start..end]);
        }
        fs::write(&prov_path, md)
            .map_err(|e| format!("failed to write {}: {e}", prov_path.display()))?;
        Ok(())
    }

    pub fn generate_video_fixtures(out_dir: &Path, nvenc_lib: &Path) -> Result<(), String> {
        let ffmpeg_exe = resolve_ffmpeg().map_err(|e| {
            format!(
                "failed to resolve bundled LGPL ffmpeg via mediaio::ffmpeg_cli::resolve_ffmpeg \
                 (stage native deps or set FORGE_NATIVE_ROOT): {e}"
            )
        })?;

        let cuda = CudaContext::new()?;
        let cuvid_caps = query_cuvid_decoder_caps(&cuda)?;
        let vaapi_report = query_vaapi_caps()?;
        let nvenc_api = NvEncApi::load(nvenc_lib)?;

        let nvenc_caps = {
            let cap_session = nvenc_api.open_session(&cuda)?;
            vec![
                cap_session.query_dimension_caps("H.264", NV_ENC_CODEC_H264_GUID)?,
                cap_session.query_dimension_caps("HEVC", NV_ENC_CODEC_HEVC_GUID)?,
            ]
        };

        for row in &nvenc_caps {
            if !row.supported
                || WIDTH < row.min_w
                || HEIGHT < row.min_h
                || WIDTH > row.max_w
                || HEIGHT > row.max_h
            {
                return Err(format!(
                    "NVENC {} caps ({}x{}..{}x{}) do not support {WIDTH}x{HEIGHT}",
                    row.codec, row.min_w, row.min_h, row.max_w, row.max_h
                ));
            }
        }

        let frames: Vec<VideoFrame> = (0..FRAME_COUNT)
            .map(|idx| generate_yuv420_frame(WIDTH, HEIGHT, idx))
            .collect();

        let h264_bytes = encode_pattern_annexb(&nvenc_api, &cuda, NvEncCodec::H264, &frames)?;
        let parsed_dims = parse_annexb_dimensions(&h264_bytes)
            .map_err(|e| format!("generated H.264 failed parse_annexb_dimensions: {e}"))?;
        if parsed_dims != (WIDTH, HEIGHT) {
            return Err(format!(
                "generated H.264 SPS reported {:?}, expected ({WIDTH}, {HEIGHT})",
                parsed_dims
            ));
        }

        let hevc_bytes = encode_pattern_annexb(&nvenc_api, &cuda, NvEncCodec::Hevc, &frames)?;

        fs::create_dir_all(out_dir)
            .map_err(|e| format!("failed to create {}: {e}", out_dir.display()))?;

        let h264_path = out_dir.join("pattern_256x256_4f.h264");
        let h265_path = out_dir.join("pattern_256x256_4f.h265");
        let mp4_h264_path = out_dir.join("pattern_256x256_4f.mp4");
        let mp4_hevc_path = out_dir.join("pattern_256x256_4f_hevc.mp4");

        fs::write(&h264_path, &h264_bytes)
            .map_err(|e| format!("failed to write {}: {e}", h264_path.display()))?;
        fs::write(&h265_path, &hevc_bytes)
            .map_err(|e| format!("failed to write {}: {e}", h265_path.display()))?;

        mux_annexb_to_mp4(&ffmpeg_exe, "h264", &h264_path, &mp4_h264_path, &[])?;
        mux_annexb_to_mp4(
            &ffmpeg_exe,
            "hevc",
            &h265_path,
            &mp4_hevc_path,
            &["-tag:v", "hvc1"],
        )?;

        let mp4_h264_bytes = fs::read(&mp4_h264_path)
            .map_err(|e| format!("failed to read {}: {e}", mp4_h264_path.display()))?;
        let mp4_hevc_bytes = fs::read(&mp4_hevc_path)
            .map_err(|e| format!("failed to read {}: {e}", mp4_hevc_path.display()))?;

        let fixtures = vec![
            FixtureEntry {
                filename: "pattern_256x256_4f.h264",
                format: "H.264 Annex B (NVENC Main)",
                size: h264_bytes.len(),
                sha256: sha256_hex(&h264_bytes),
            },
            FixtureEntry {
                filename: "pattern_256x256_4f.h265",
                format: "HEVC Annex B (NVENC Main)",
                size: hevc_bytes.len(),
                sha256: sha256_hex(&hevc_bytes),
            },
            FixtureEntry {
                filename: "pattern_256x256_4f.mp4",
                format: "MP4 (`avc1`, stream-copy muxed from `.h264`)",
                size: mp4_h264_bytes.len(),
                sha256: sha256_hex(&mp4_h264_bytes),
            },
            FixtureEntry {
                filename: "pattern_256x256_4f_hevc.mp4",
                format: "MP4 (`hvc1`, stream-copy muxed from `.h265`)",
                size: mp4_hevc_bytes.len(),
                sha256: sha256_hex(&mp4_hevc_bytes),
            },
        ];

        let host_os = detect_host_os();
        let nvidia_driver = detect_nvidia_driver_version(&nvenc_api.lib_path);

        write_provenance(
            out_dir,
            &ProvenanceReport {
                host_os: &host_os,
                gpu_name: &cuda.gpu_name,
                nvidia_driver: &nvidia_driver,
                cuda_driver_ver: cuda.driver_version,
                nvenc_api: &nvenc_api,
                cuvid_caps: &cuvid_caps,
                nvenc_caps: &nvenc_caps,
                vaapi: &vaapi_report,
                fixtures: &fixtures,
            },
        )?;

        println!("Generated WP-F1 codec fixtures in {}:", out_dir.display());
        for entry in &fixtures {
            println!(
                "  {:<28} {:>7} bytes  sha256={}",
                entry.filename, entry.size, entry.sha256
            );
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // GAP3-02: royalty-free AV1 (Ada NVENC) fixtures
    // -------------------------------------------------------------------------

    const AV1_SECTION_HEADING: &str = "## GAP3-02 AV1 Fixtures (Linux Ada NVENC)";
    const WP_F2_SECTION_HEADING: &str = "## WP-F2 Audio Fixtures";
    const IVF_FILE: &str = "pattern_256x256_4f.ivf";
    const AV1_MP4_FILE: &str = "pattern_256x256_4f_av1.mp4";

    const OBU_SEQUENCE_HEADER: u8 = 1;
    const OBU_TEMPORAL_DELIMITER: u8 = 2;
    const OBU_FRAME_HEADER: u8 = 3;
    const OBU_FRAME: u8 = 6;

    /// Wraps one AV1 temporal unit per frame in an IVF container (`DKIF`, `AV01`, timebase
    /// `1/FPS`, frame `i` at PTS `i`).
    fn write_ivf(packets: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + packets.iter().map(|p| 12 + p.len()).sum::<usize>());
        out.extend_from_slice(b"DKIF");
        out.extend_from_slice(&0_u16.to_le_bytes()); // version
        out.extend_from_slice(&32_u16.to_le_bytes()); // header size
        out.extend_from_slice(b"AV01");
        out.extend_from_slice(&(WIDTH as u16).to_le_bytes());
        out.extend_from_slice(&(HEIGHT as u16).to_le_bytes());
        out.extend_from_slice(&FPS.to_le_bytes()); // timebase denominator (rate)
        out.extend_from_slice(&1_u32.to_le_bytes()); // timebase numerator (scale)
        out.extend_from_slice(&(packets.len() as u32).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes()); // unused
        for (pts, pkt) in packets.iter().enumerate() {
            out.extend_from_slice(&(pkt.len() as u32).to_le_bytes());
            out.extend_from_slice(&(pts as u64).to_le_bytes());
            out.extend_from_slice(pkt);
        }
        out
    }

    fn read_leb128(data: &[u8], pos: &mut usize) -> Result<u64, String> {
        let mut value = 0_u64;
        for i in 0..8 {
            let byte = *data.get(*pos).ok_or("truncated leb128")?;
            *pos += 1;
            value |= u64::from(byte & 0x7F) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("leb128 longer than 8 bytes".into())
    }

    /// Splits a low-overhead AV1 OBU stream (every OBU carries `obu_has_size_field`) into
    /// `(obu_type, payload)` pairs.
    fn split_obus(data: &[u8]) -> Result<Vec<(u8, &[u8])>, String> {
        let mut obus = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let header = data[pos];
            if header & 0x80 != 0 {
                return Err(format!("OBU at byte {pos} has forbidden bit set"));
            }
            let obu_type = (header >> 3) & 0x0F;
            let has_extension = header & 0x04 != 0;
            if header & 0x02 == 0 {
                return Err(format!("OBU at byte {pos} lacks obu_has_size_field"));
            }
            pos += 1 + usize::from(has_extension);
            let size = read_leb128(data, &mut pos)? as usize;
            let payload = data
                .get(pos..pos + size)
                .ok_or_else(|| format!("OBU type {obu_type} overruns its temporal unit"))?;
            obus.push((obu_type, payload));
            pos += size;
        }
        Ok(obus)
    }

    struct BitReader<'a> {
        data: &'a [u8],
        bit: usize,
    }

    impl BitReader<'_> {
        fn read(&mut self, n: u32) -> Result<u32, String> {
            let mut v = 0_u32;
            for _ in 0..n {
                let byte = *self
                    .data
                    .get(self.bit / 8)
                    .ok_or("truncated sequence header")?;
                v = (v << 1) | u32::from((byte >> (7 - self.bit % 8)) & 1);
                self.bit += 1;
            }
            Ok(v)
        }
    }

    /// Parses `seq_profile` and `max_frame_{width,height}_minus_1 + 1` from an AV1
    /// `sequence_header_obu()` (AV1 spec §5.5; no timing/decoder model info, as NVENC emits
    /// with `enableTimingInfo = enableDecoderModelInfo = 0`).
    fn parse_av1_sequence_header(payload: &[u8]) -> Result<(u32, u32, u32), String> {
        let mut r = BitReader {
            data: payload,
            bit: 0,
        };
        let seq_profile = r.read(3)?;
        let _still_picture = r.read(1)?;
        let reduced_still_picture_header = r.read(1)?;
        if reduced_still_picture_header == 1 {
            r.read(5)?; // seq_level_idx[0]
        } else {
            if r.read(1)? == 1 {
                return Err("sequence header carries timing_info (unexpected for fixture)".into());
            }
            let initial_display_delay_present = r.read(1)?;
            let op_count = r.read(5)? + 1;
            for _ in 0..op_count {
                r.read(12)?; // operating_point_idc
                if r.read(5)? > 7 {
                    r.read(1)?; // seq_tier
                }
                if initial_display_delay_present == 1 && r.read(1)? == 1 {
                    r.read(4)?;
                }
            }
        }
        let width_bits = r.read(4)? + 1;
        let height_bits = r.read(4)? + 1;
        let width = r.read(width_bits)? + 1;
        let height = r.read(height_bits)? + 1;
        Ok((seq_profile, width, height))
    }

    /// Verifies the NVENC AV1 output: one temporal unit per frame, each starting with a
    /// temporal delimiter and carrying exactly one shown frame, a sequence header announcing
    /// `WIDTH x HEIGHT` Main profile in the first unit.
    fn validate_av1_temporal_units(packets: &[Vec<u8>]) -> Result<(), String> {
        if packets.len() != FRAME_COUNT as usize {
            return Err(format!(
                "NVENC AV1 produced {} temporal units, expected {FRAME_COUNT}",
                packets.len()
            ));
        }
        for (idx, tu) in packets.iter().enumerate() {
            let obus = split_obus(tu).map_err(|e| format!("AV1 temporal unit {idx}: {e}"))?;
            if obus.first().map(|o| o.0) != Some(OBU_TEMPORAL_DELIMITER) {
                return Err(format!(
                    "AV1 temporal unit {idx} does not start with a temporal delimiter"
                ));
            }
            let frames = obus
                .iter()
                .filter(|o| o.0 == OBU_FRAME || o.0 == OBU_FRAME_HEADER)
                .count();
            if frames != 1 {
                return Err(format!(
                    "AV1 temporal unit {idx} carries {frames} frame/frame-header OBUs, expected 1"
                ));
            }
            let seq = obus.iter().find(|o| o.0 == OBU_SEQUENCE_HEADER);
            match (idx, seq) {
                (0, None) => return Err("first AV1 temporal unit lacks a sequence header".into()),
                (_, Some((_, payload))) => {
                    let (profile, w, h) = parse_av1_sequence_header(payload)?;
                    if (profile, w, h) != (0, WIDTH, HEIGHT) {
                        return Err(format!(
                            "AV1 sequence header reports profile {profile} {w}x{h}, expected Main {WIDTH}x{HEIGHT}"
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn format_guid(g: Guid) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2..]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    }

    /// Returns the byte range of the AV1 section (heading up to the next `## ` heading).
    fn av1_section_range(text: &str) -> Option<(usize, usize)> {
        let start = text.find(AV1_SECTION_HEADING)?;
        let body = start + AV1_SECTION_HEADING.len();
        let end = text[body..]
            .find("\n## ")
            .map_or(text.len(), |i| body + i + 1);
        Some((start, end))
    }

    /// Inserts or replaces the AV1 section, keeping every other section byte-for-byte.
    fn upsert_av1_section(existing: &str, section: &str) -> String {
        if let Some((start, end)) = av1_section_range(existing) {
            return format!("{}{section}{}", &existing[..start], &existing[end..]);
        }
        if let Some(at) = existing.find(WP_F2_SECTION_HEADING) {
            return format!("{}{section}{}", &existing[..at], &existing[at..]);
        }
        let sep = if existing.is_empty() || existing.ends_with("\n\n") {
            ""
        } else if existing.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        format!("{existing}{sep}{section}")
    }

    struct Av1Report<'a> {
        host_os: &'a str,
        gpu_name: &'a str,
        nvidia_driver: &'a str,
        cuda_driver_ver: (i32, i32),
        nvenc_api: &'a NvEncApi,
        codec_guid_count: usize,
        av1_profile_guids: &'a [Guid],
        nvenc_caps: &'a CodecCapRow,
        nvdec_caps: &'a CodecCapRow,
        fixtures: &'a [FixtureEntry],
    }

    fn render_av1_section(r: &Av1Report<'_>) -> String {
        let mut md = String::new();
        let _ = writeln!(md, "{AV1_SECTION_HEADING}\n");
        let _ = writeln!(
            md,
            "AV1 is royalty-free (AOMedia Patent License 1.0) and is the always-available fallback\n\
             format in `docs/DECISIONS.md` (Codecs). These fixtures carry the same first-party\n\
             `generate_yuv420_frame(256, 256, i)` content as the WP-F1 fixtures, encoded by the\n\
             GPU's NVENC AV1 engine; bundled LGPL FFmpeg only stream-copies (`-c:v copy`) the IVF\n\
             into MP4 and never encodes.\n"
        );
        let _ = writeln!(
            md,
            "- **Generator command:** `cargo run -p mediaio --example gen_codec_fixtures -- --av1`"
        );
        let _ = writeln!(md, "- **Host OS:** {}", r.host_os);
        let _ = writeln!(md, "- **GPU:** {}", r.gpu_name);
        let _ = writeln!(
            md,
            "- **NVIDIA driver:** `{}` (CUDA driver API {}.{}, NVENC max API {}.{})",
            r.nvidia_driver,
            r.cuda_driver_ver.0,
            r.cuda_driver_ver.1,
            r.nvenc_api.max_api_version.0,
            r.nvenc_api.max_api_version.1
        );
        let _ = writeln!(
            md,
            "- **NVENC library (`DynLib::open_path`):** `{}`",
            r.nvenc_api.lib_path
        );
        let _ = writeln!(
            md,
            "- **Codec GUID:** `NV_ENC_CODEC_AV1_GUID` (`{}`) listed by `nvEncGetEncodeGUIDs` ({} codec GUIDs enumerated)",
            format_guid(NV_ENC_CODEC_AV1_GUID),
            r.codec_guid_count
        );
        let _ = writeln!(
            md,
            "- **Profile GUID:** `NV_ENC_AV1_PROFILE_MAIN_GUID` (`{}`) listed by `nvEncGetEncodeProfileGUIDs` ({} AV1 profile GUIDs enumerated)",
            format_guid(NV_ENC_AV1_PROFILE_MAIN_GUID),
            r.av1_profile_guids.len()
        );
        let _ = writeln!(
            md,
            "- **Encoder settings:** NVENC Preset `P4`, `HIGH_QUALITY` tuning, ConstQP `{CONST_QP}`, \
             AV1 Main profile (8-bit 4:2:0 NV12), `gopLength={FRAME_COUNT}`, `idrPeriod={FRAME_COUNT}`, \
             `frameIntervalP=1` (no B-frames), `repeatSeqHdr=1`, low-overhead OBU format \
             (`outputAnnexBFormat=0`), `{FPS}` fps."
        );
        let _ = writeln!(
            md,
            "- **Containers:** IVF written by the generator (32-byte `DKIF` header, FourCC `AV01`, \
             timebase `1/{FPS}`, one temporal unit per frame at PTS `0..{}`); MP4 (`av01` + `av1C`) \
             via bundled LGPL `ffmpeg -f ivf -c:v copy` only.",
            FRAME_COUNT - 1
        );
        let _ = writeln!(
            md,
            "- **Bitstream check:** {FRAME_COUNT} temporal units, each opening with a temporal \
             delimiter OBU and carrying one frame; the sequence header OBU parses as \
             `seq_profile=0`, `max_frame_width/height={WIDTH}x{HEIGHT}`.\n"
        );

        let _ = writeln!(md, "### AV1 Hardware Capability Caps (Live-Queried)\n");
        let _ = writeln!(
            md,
            "| Engine | Codec | Supported | Min width | Min height | Max width | Max height |"
        );
        let _ = writeln!(md, "|---|---|---|---:|---:|---:|---:|");
        for (engine, row) in [
            (
                "NVENC (`NvEncGetEncodeCaps`: `NV_ENC_CAPS_WIDTH_MIN`/`HEIGHT_MIN`/`WIDTH_MAX`/`HEIGHT_MAX`)",
                r.nvenc_caps,
            ),
            ("NVDEC (`cuvidGetDecoderCaps`, 8-bit 4:2:0)", r.nvdec_caps),
        ] {
            let _ = writeln!(
                md,
                "| {engine} | {} | {} | {} | {} | {} | {} |",
                row.codec,
                if row.supported { "yes" } else { "no" },
                row.min_w,
                row.min_h,
                row.max_w,
                row.max_h
            );
        }
        let _ = writeln!(md);

        let _ = writeln!(md, "### AV1 Generated Files & SHA-256 Checksums\n");
        let _ = writeln!(
            md,
            "| File | Format | Dimensions | Frames | Size (bytes) | SHA-256 |"
        );
        let _ = writeln!(md, "|---|---|---|---:|---:|---|");
        for entry in r.fixtures {
            let _ = writeln!(
                md,
                "| `{}` | {} | {}x{} | {} | {} | `{}` |",
                entry.filename, entry.format, WIDTH, HEIGHT, FRAME_COUNT, entry.size, entry.sha256
            );
        }
        let _ = writeln!(md);
        md
    }

    pub fn generate_av1_fixtures(out_dir: &Path, nvenc_lib: &Path) -> Result<(), String> {
        let ffmpeg_exe = resolve_ffmpeg().map_err(|e| {
            format!(
                "failed to resolve bundled LGPL ffmpeg via mediaio::ffmpeg_cli::resolve_ffmpeg \
                 (stage native deps or set FORGE_NATIVE_ROOT): {e}"
            )
        })?;

        let cuda = CudaContext::new()?;
        let nvdec_caps = query_cuvid_decoder_caps(&cuda)?
            .into_iter()
            .find(|row| row.codec == "AV1")
            .ok_or("cuvidGetDecoderCaps returned no AV1 row")?;
        let nvenc_api = NvEncApi::load(nvenc_lib)?;

        let (codec_guid_count, av1_profile_guids, nvenc_caps) = {
            let session = nvenc_api.open_session(&cuda)?;
            let codecs = session.list_guids(None)?;
            if !codecs.contains(&NV_ENC_CODEC_AV1_GUID) {
                return Err(format!(
                    "this GPU's NVENC does not list NV_ENC_CODEC_AV1_GUID among {} codec GUIDs \
                     (AV1 encode needs an Ada-generation or newer NVIDIA GPU)",
                    codecs.len()
                ));
            }
            let profiles = session.list_guids(Some(NV_ENC_CODEC_AV1_GUID))?;
            if !profiles.contains(&NV_ENC_AV1_PROFILE_MAIN_GUID) {
                return Err("NVENC AV1 does not list NV_ENC_AV1_PROFILE_MAIN_GUID".into());
            }
            let caps = session.query_dimension_caps("AV1", NV_ENC_CODEC_AV1_GUID)?;
            (codecs.len(), profiles, caps)
        };
        for row in [&nvenc_caps, &nvdec_caps] {
            if !row.supported
                || WIDTH < row.min_w
                || HEIGHT < row.min_h
                || WIDTH > row.max_w
                || HEIGHT > row.max_h
            {
                return Err(format!(
                    "{} caps ({}x{}..{}x{}, supported={}) do not cover {WIDTH}x{HEIGHT}",
                    row.codec, row.min_w, row.min_h, row.max_w, row.max_h, row.supported
                ));
            }
        }

        let frames: Vec<VideoFrame> = (0..FRAME_COUNT)
            .map(|idx| generate_yuv420_frame(WIDTH, HEIGHT, idx))
            .collect();
        let temporal_units = encode_pattern_packets(&nvenc_api, &cuda, NvEncCodec::Av1, &frames)?;
        validate_av1_temporal_units(&temporal_units)?;

        fs::create_dir_all(out_dir)
            .map_err(|e| format!("failed to create {}: {e}", out_dir.display()))?;
        let ivf_path = out_dir.join(IVF_FILE);
        let mp4_path = out_dir.join(AV1_MP4_FILE);
        let ivf_bytes = write_ivf(&temporal_units);
        fs::write(&ivf_path, &ivf_bytes)
            .map_err(|e| format!("failed to write {}: {e}", ivf_path.display()))?;
        mux_annexb_to_mp4(&ffmpeg_exe, "ivf", &ivf_path, &mp4_path, &[])?;
        let mp4_bytes = fs::read(&mp4_path)
            .map_err(|e| format!("failed to read {}: {e}", mp4_path.display()))?;
        if !mp4_bytes.windows(4).any(|w| w == b"av1C") {
            return Err(format!(
                "{} lacks an `av1C` configuration box",
                mp4_path.display()
            ));
        }

        let fixtures = vec![
            FixtureEntry {
                filename: IVF_FILE,
                format: "IVF (`AV01`, low-overhead AV1 OBUs, NVENC Main)",
                size: ivf_bytes.len(),
                sha256: sha256_hex(&ivf_bytes),
            },
            FixtureEntry {
                filename: AV1_MP4_FILE,
                format: "MP4 (`av01` + `av1C`, stream-copy muxed from the IVF)",
                size: mp4_bytes.len(),
                sha256: sha256_hex(&mp4_bytes),
            },
        ];

        let host_os = detect_host_os();
        let nvidia_driver = detect_nvidia_driver_version(&nvenc_api.lib_path);
        let section = render_av1_section(&Av1Report {
            host_os: &host_os,
            gpu_name: &cuda.gpu_name,
            nvidia_driver: &nvidia_driver,
            cuda_driver_ver: cuda.driver_version,
            nvenc_api: &nvenc_api,
            codec_guid_count,
            av1_profile_guids: &av1_profile_guids,
            nvenc_caps: &nvenc_caps,
            nvdec_caps: &nvdec_caps,
            fixtures: &fixtures,
        });
        let prov_path = out_dir.join("PROVENANCE.md");
        let existing = match fs::read_to_string(&prov_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("failed to read {}: {e}", prov_path.display())),
        };
        fs::write(&prov_path, upsert_av1_section(&existing, &section))
            .map_err(|e| format!("failed to write {}: {e}", prov_path.display()))?;

        println!(
            "Generated GAP3-02 AV1 codec fixtures in {}:",
            out_dir.display()
        );
        for entry in &fixtures {
            println!(
                "  {:<28} {:>7} bytes  sha256={}",
                entry.filename, entry.size, entry.sha256
            );
        }
        Ok(())
    }
}
