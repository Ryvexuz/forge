//! `VaApi` hardware H.264 and HEVC video decode backend (CODEC-design.md §2.4, §3.3, WP-4 + GAP4-01).
//!
//! Linux-only: loads the OS-provided MIT `libva.so.2` and `libva-drm.so.2` exclusively through
//! [`foundation::dynlib::DynLib::open_system_library`] (both already in WP-2's
//! `ALLOWED_UNIX_SYSTEM_LIBS`), with minimal hand-written `#[repr(C)]` declarations of the
//! `va/va.h`, `va/va_dec_hevc.h`, and `va/va_drm.h` ABI (zero new Cargo deps, zero GPL distro
//! `libavcodec.so`).
//!
//! - **Probe (never `dlopen`-only):** scans `/dev/dri/renderD128..=135` (cleanly skipping
//!   non-VA nodes such as NVIDIA `renderD129`), opens `vaGetDisplayDRM` → `vaInitialize` →
//!   `vaQueryConfigEntrypoints` (`VAEntrypointVLD`) + `vaQuerySurfaceAttributes` min/max caps.
//!   Reports `Available { hw: true }` for `VideoCodec::H264` and `VideoCodec::Hevc` when VLD
//!   profiles are exposed on an AMD/Intel VA-API device, and `BackendStatus::UnsupportedProfile`
//!   for `Av1` and `Vp9` until follow-on bitstream parsers land (CODEC-design.md §2.4, §3.3).
//! - **Pipelines:**
//!   - H.264: bounded pure-Rust Annex B / `avcC` + SPS/PPS/slice/DPB parser (`codec/bitstream.rs`)
//!     → `VAPictureParameterBufferH264` / `VAIQMatrixBufferH264` / `VASliceParameterBufferH264` /
//!     `VASliceDataBufferType` → `vaBeginPicture`/`vaRenderPicture`/`vaEndPicture` →
//!     `vaSyncSurface` → `vaDeriveImage`/`vaGetImage` (NV12/I420/YV12 → planar YUV420p).
//!   - HEVC: bounded pure-Rust Annex B / `hvcC` + VPS/SPS/PPS/slice/RPS/DPB parser
//!     (`codec/hevc_bitstream.rs`) → `VAPictureParameterBufferHEVC` / `VAIQMatrixBufferHEVC` /
//!     `VASliceParameterBufferHEVC` / `VASliceDataBufferType` → shared `VaDecodeSession` and
//!     NV12/I420/YV12 readback into the caller's reusable [`VideoFrame`].
//!
//! On non-Linux targets the backend is registered cleanly and reports `MissingLibrary`.

#[cfg(any(target_os = "linux", test))]
#[path = "bitstream.rs"]
pub(crate) mod bitstream;

#[cfg(any(target_os = "linux", test))]
#[path = "hevc_bitstream.rs"]
pub(crate) mod hevc_bitstream;

use crate::codec::backends::BackendEntry;
use crate::codec::types::{
    AudioCodec, BackendProbe, BackendStatus, CodecBackendId, CodecDirection, CodecError,
    CodecPolicy, VideoCodec, VideoDecoder, VideoStreamConfig,
};

pub(crate) const BACKEND_ENTRY: BackendEntry = BackendEntry {
    id: CodecBackendId::VaApi,
    name: "vaapi",
    probe_video,
    probe_audio,
    create_video_decoder: Some(create_video_decoder),
    create_audio_decoder: None,
    create_video_encoder: None,
    create_audio_encoder: None,
};

fn probe_audio(
    codec: AudioCodec,
    _direction: CodecDirection,
    _policy: CodecPolicy,
) -> BackendProbe {
    BackendProbe::unavailable(
        BackendStatus::UnsupportedProfile,
        format!("VA-API is a video-only decoder; `{codec}` audio is not supported"),
    )
}

fn probe_video(codec: VideoCodec, direction: CodecDirection, _policy: CodecPolicy) -> BackendProbe {
    if direction != CodecDirection::Decode {
        return BackendProbe::unavailable(
            BackendStatus::UnsupportedProfile,
            "VA-API backend is decode-only",
        );
    }
    match codec {
        VideoCodec::H264 => platform::probe_h264(),
        VideoCodec::Hevc => platform::probe_hevc(),
        VideoCodec::Av1 | VideoCodec::Vp9 => BackendProbe::unavailable(
            BackendStatus::UnsupportedProfile,
            format!(
                "VA-API implements H.264 and HEVC decode; `{codec}` VA-API parser is follow-on"
            ),
        ),
        VideoCodec::Ffv1 | VideoCodec::Vp8 | VideoCodec::Mjpeg => BackendProbe::unavailable(
            BackendStatus::UnsupportedProfile,
            format!("`{codec}` is not decoded by the VA-API backend"),
        ),
    }
}

fn create_video_decoder(
    config: &VideoStreamConfig,
    _policy: CodecPolicy,
) -> Result<Box<dyn VideoDecoder>, CodecError> {
    let create_fn = match config.codec {
        VideoCodec::H264 => platform::create_h264,
        VideoCodec::Hevc => platform::create_hevc,
        other => {
            return Err(CodecError::UnsupportedProfile(format!(
                "VA-API backend implements H.264 and HEVC decode only; `{other}` is unsupported"
            )));
        }
    };
    if config.width > 0 && config.height > 0 {
        config
            .limits
            .check_dimensions(config.width, config.height, 4)
            .map_err(CodecError::LimitsExceeded)?;
    }
    create_fn(config)
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use crate::codec::types::{
        BackendProbe, BackendStatus, CodecBackendId, CodecError, VideoDecoder, VideoStreamConfig,
    };

    const DETAIL: &str = "the VA-API backend is implemented for Linux only in this build";

    pub(super) fn probe_h264() -> BackendProbe {
        BackendProbe::unavailable(BackendStatus::MissingLibrary, DETAIL)
    }

    pub(super) fn probe_hevc() -> BackendProbe {
        BackendProbe::unavailable(BackendStatus::MissingLibrary, DETAIL)
    }

    pub(super) fn create_h264(
        _config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        Err(CodecError::BackendFailed {
            backend: CodecBackendId::VaApi,
            detail: DETAIL.into(),
        })
    }

    pub(super) fn create_hevc(
        _config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        Err(CodecError::BackendFailed {
            backend: CodecBackendId::VaApi,
            detail: DETAIL.into(),
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::VecDeque;
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::fs::{File, OpenOptions};
    use std::mem::{offset_of, size_of};
    use std::os::fd::AsRawFd;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use foundation::dynlib::DynLib;

    use super::bitstream::{
        DpbPic, H264Dpb, H264Extradata, MAX_DPB_FRAMES, MAX_REF_LIST_LEN, Pps, SLICE_TYPE_B,
        ScalingMatrices, SliceHeader, Sps,
    };
    use super::hevc_bitstream::{
        HEVC_SLICE_B, HEVC_SLICE_I, HevcDpb, HevcDpbPic, HevcExtradata, HevcNalHeader, HevcPps,
        HevcRefState, HevcRpsRole, HevcScalingLists, HevcSliceHeader, HevcSps, HevcVps,
        MAX_HEVC_REF_FRAMES, MAX_TILE_COLUMNS, MAX_TILE_ROWS, NAL_EOB_NUT, NAL_EOS_NUT, NAL_PPS,
        NAL_SPS, NAL_VPS,
    };
    use crate::codec::types::{
        BackendProbe, BackendStatus, CodecBackendId, CodecError, EncodedPacket, VideoDecoder,
        VideoStreamConfig,
    };
    use crate::limits::DecodeLimits;
    use crate::video::VideoFrame;

    // ---------------------------------------------------------------------------------------
    // libva 2.x (`va/va.h`, `va/va_drm.h`) C ABI declarations (LP64 Linux)
    // ---------------------------------------------------------------------------------------

    type VaStatus = c_int;
    type VaDisplay = *mut c_void;
    type VaConfigId = c_uint;
    type VaContextId = c_uint;
    type VaSurfaceId = c_uint;
    type VaBufferId = c_uint;
    type VaImageId = c_uint;
    type VaMessageCallback = unsafe extern "C" fn(*mut c_void, *const c_char);

    const VA_STATUS_SUCCESS: VaStatus = 0;
    const VA_INVALID_ID: c_uint = 0xFFFF_FFFF;
    const VA_INVALID_SURFACE: VaSurfaceId = VA_INVALID_ID;

    const VA_PROFILE_H264_BASELINE: c_int = 5;
    const VA_PROFILE_H264_MAIN: c_int = 6;
    const VA_PROFILE_H264_HIGH: c_int = 7;
    const VA_PROFILE_H264_CONSTRAINED_BASELINE: c_int = 13;
    const VA_PROFILE_HEVC_MAIN: c_int = 17;

    const VA_ENTRYPOINT_VLD: c_int = 1;

    const VA_CONFIG_ATTRIB_RT_FORMAT: c_int = 0;
    const VA_RT_FORMAT_YUV420: c_uint = 0x0000_0001;

    const VA_SURFACE_ATTRIB_MIN_WIDTH: c_int = 2;
    const VA_SURFACE_ATTRIB_MAX_WIDTH: c_int = 3;
    const VA_SURFACE_ATTRIB_MIN_HEIGHT: c_int = 4;
    const VA_SURFACE_ATTRIB_MAX_HEIGHT: c_int = 5;
    const VA_GENERIC_VALUE_TYPE_INTEGER: c_int = 1;

    const VA_BUFFER_TYPE_PICTURE_PARAM: c_int = 0;
    const VA_BUFFER_TYPE_IQ_MATRIX: c_int = 1;
    const VA_BUFFER_TYPE_SLICE_PARAM: c_int = 4;
    const VA_BUFFER_TYPE_SLICE_DATA: c_int = 5;

    const VA_PROGRESSIVE: c_int = 0x0000_0001;
    const VA_SLICE_DATA_FLAG_ALL: u32 = 0x0000_0000;

    const VA_PICTURE_H264_INVALID: u32 = 0x0000_0001;
    const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x0000_0008;
    const VA_PICTURE_H264_LONG_TERM_REFERENCE: u32 = 0x0000_0010;

    const VA_PICTURE_HEVC_INVALID: u32 = 0x0000_0001;
    const VA_PICTURE_HEVC_LONG_TERM_REFERENCE: u32 = 0x0000_0008;
    const VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE: u32 = 0x0000_0010;
    const VA_PICTURE_HEVC_RPS_ST_CURR_AFTER: u32 = 0x0000_0020;
    const VA_PICTURE_HEVC_RPS_LT_CURR: u32 = 0x0000_0040;

    const VA_FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
    const VA_FOURCC_I420: u32 = u32::from_le_bytes(*b"I420");
    const VA_FOURCC_YV12: u32 = u32::from_le_bytes(*b"YV12");

    /// Number of VA surfaces allocated per decode session (`MAX_DPB_FRAMES + 4` headroom).
    const SURFACE_POOL_SIZE: usize = MAX_DPB_FRAMES + 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaConfigAttrib {
        attrib_type: c_int,
        value: u32,
    }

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

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaPictureH264 {
        picture_id: VaSurfaceId,
        frame_idx: u32,
        flags: u32,
        top_field_order_cnt: i32,
        bottom_field_order_cnt: i32,
        va_reserved: [u32; 4],
    }

    impl VaPictureH264 {
        const fn invalid() -> Self {
            Self {
                picture_id: VA_INVALID_SURFACE,
                frame_idx: 0,
                flags: VA_PICTURE_H264_INVALID,
                top_field_order_cnt: 0,
                bottom_field_order_cnt: 0,
                va_reserved: [0; 4],
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaPictureParameterBufferH264 {
        curr_pic: VaPictureH264,
        reference_frames: [VaPictureH264; 16],
        picture_width_in_mbs_minus1: u16,
        picture_height_in_mbs_minus1: u16,
        bit_depth_luma_minus8: u8,
        bit_depth_chroma_minus8: u8,
        num_ref_frames: u8,
        seq_fields: u32,
        num_slice_groups_minus1: u8,
        slice_group_map_type: u8,
        slice_group_change_rate_minus1: u16,
        pic_init_qp_minus26: i8,
        pic_init_qs_minus26: i8,
        chroma_qp_index_offset: i8,
        second_chroma_qp_index_offset: i8,
        pic_fields: u32,
        frame_num: u16,
        va_reserved: [u32; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaIqMatrixBufferH264 {
        scaling_list_4x4: [[u8; 16]; 6],
        scaling_list_8x8: [[u8; 64]; 2],
        va_reserved: [u32; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaSliceParameterBufferH264 {
        slice_data_size: u32,
        slice_data_offset: u32,
        slice_data_flag: u32,
        slice_data_bit_offset: u16,
        first_mb_in_slice: u16,
        slice_type: u8,
        direct_spatial_mv_pred_flag: u8,
        num_ref_idx_l0_active_minus1: u8,
        num_ref_idx_l1_active_minus1: u8,
        cabac_init_idc: u8,
        slice_qp_delta: i8,
        disable_deblocking_filter_idc: u8,
        slice_alpha_c0_offset_div2: i8,
        slice_beta_offset_div2: i8,
        ref_pic_list0: [VaPictureH264; 32],
        ref_pic_list1: [VaPictureH264; 32],
        luma_log2_weight_denom: u8,
        chroma_log2_weight_denom: u8,
        luma_weight_l0_flag: u8,
        luma_weight_l0: [i16; 32],
        luma_offset_l0: [i16; 32],
        chroma_weight_l0_flag: u8,
        chroma_weight_l0: [[i16; 2]; 32],
        chroma_offset_l0: [[i16; 2]; 32],
        luma_weight_l1_flag: u8,
        luma_weight_l1: [i16; 32],
        luma_offset_l1: [i16; 32],
        chroma_weight_l1_flag: u8,
        chroma_weight_l1: [[i16; 2]; 32],
        chroma_offset_l1: [[i16; 2]; 32],
        va_reserved: [u32; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaPictureHevc {
        picture_id: VaSurfaceId,
        pic_order_cnt: i32,
        flags: u32,
        va_reserved: [u32; 4],
    }

    impl VaPictureHevc {
        const fn invalid() -> Self {
            Self {
                picture_id: VA_INVALID_SURFACE,
                pic_order_cnt: 0,
                flags: VA_PICTURE_HEVC_INVALID,
                va_reserved: [0; 4],
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaPictureParameterBufferHevc {
        curr_pic: VaPictureHevc,
        reference_frames: [VaPictureHevc; MAX_HEVC_REF_FRAMES],
        pic_width_in_luma_samples: u16,
        pic_height_in_luma_samples: u16,
        pic_fields: u32,
        sps_max_dec_pic_buffering_minus1: u8,
        bit_depth_luma_minus8: u8,
        bit_depth_chroma_minus8: u8,
        pcm_sample_bit_depth_luma_minus1: u8,
        pcm_sample_bit_depth_chroma_minus1: u8,
        log2_min_luma_coding_block_size_minus3: u8,
        log2_diff_max_min_luma_coding_block_size: u8,
        log2_min_transform_block_size_minus2: u8,
        log2_diff_max_min_transform_block_size: u8,
        log2_min_pcm_luma_coding_block_size_minus3: u8,
        log2_diff_max_min_pcm_luma_coding_block_size: u8,
        max_transform_hierarchy_depth_intra: u8,
        max_transform_hierarchy_depth_inter: u8,
        init_qp_minus26: i8,
        diff_cu_qp_delta_depth: u8,
        pps_cb_qp_offset: i8,
        pps_cr_qp_offset: i8,
        log2_parallel_merge_level_minus2: u8,
        num_tile_columns_minus1: u8,
        num_tile_rows_minus1: u8,
        column_width_minus1: [u16; MAX_TILE_COLUMNS],
        row_height_minus1: [u16; MAX_TILE_ROWS],
        slice_parsing_fields: u32,
        log2_max_pic_order_cnt_lsb_minus4: u8,
        num_short_term_ref_pic_sets: u8,
        num_long_term_ref_pic_sps: u8,
        num_ref_idx_l0_default_active_minus1: u8,
        num_ref_idx_l1_default_active_minus1: u8,
        pps_beta_offset_div2: i8,
        pps_tc_offset_div2: i8,
        num_extra_slice_header_bits: u8,
        st_rps_bits: u32,
        va_reserved: [u32; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaIqMatrixBufferHevc {
        scaling_list_4x4: [[u8; 16]; 6],
        scaling_list_8x8: [[u8; 64]; 6],
        scaling_list_16x16: [[u8; 64]; 6],
        scaling_list_32x32: [[u8; 64]; 2],
        scaling_list_dc_16x16: [u8; 6],
        scaling_list_dc_32x32: [u8; 2],
        va_reserved: [u32; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaSliceParameterBufferHevc {
        slice_data_size: u32,
        slice_data_offset: u32,
        slice_data_flag: u32,
        slice_data_byte_offset: u32,
        slice_segment_address: u32,
        ref_pic_list: [[u8; MAX_HEVC_REF_FRAMES]; 2],
        long_slice_flags: u32,
        collocated_ref_idx: u8,
        num_ref_idx_l0_active_minus1: u8,
        num_ref_idx_l1_active_minus1: u8,
        slice_qp_delta: i8,
        slice_cb_qp_offset: i8,
        slice_cr_qp_offset: i8,
        slice_beta_offset_div2: i8,
        slice_tc_offset_div2: i8,
        luma_log2_weight_denom: u8,
        delta_chroma_log2_weight_denom: i8,
        delta_luma_weight_l0: [i8; MAX_HEVC_REF_FRAMES],
        luma_offset_l0: [i8; MAX_HEVC_REF_FRAMES],
        delta_chroma_weight_l0: [[i8; 2]; MAX_HEVC_REF_FRAMES],
        chroma_offset_l0: [[i8; 2]; MAX_HEVC_REF_FRAMES],
        delta_luma_weight_l1: [i8; MAX_HEVC_REF_FRAMES],
        luma_offset_l1: [i8; MAX_HEVC_REF_FRAMES],
        delta_chroma_weight_l1: [[i8; 2]; MAX_HEVC_REF_FRAMES],
        chroma_offset_l1: [[i8; 2]; MAX_HEVC_REF_FRAMES],
        five_minus_max_num_merge_cand: u8,
        num_entry_point_offsets: u16,
        entry_offset_to_subset_array: u16,
        slice_data_num_emu_prevn_bytes: u16,
        va_reserved: [u32; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaImageFormat {
        fourcc: u32,
        byte_order: u32,
        bits_per_pixel: u32,
        depth: u32,
        red_mask: u32,
        green_mask: u32,
        blue_mask: u32,
        alpha_mask: u32,
        va_reserved: [u32; 4],
    }

    impl VaImageFormat {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer fields.
            unsafe { core::mem::zeroed() }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VaImage {
        image_id: VaImageId,
        format: VaImageFormat,
        buf: VaBufferId,
        width: u16,
        height: u16,
        data_size: u32,
        num_planes: u32,
        pitches: [u32; 3],
        offsets: [u32; 3],
        num_palette_entries: i32,
        entry_bytes: i32,
        component_order: [i8; 4],
        va_reserved: [u32; 4],
    }

    impl VaImage {
        fn zeroed() -> Self {
            // SAFETY: All-zero representation is valid for integer/array fields.
            unsafe { core::mem::zeroed() }
        }
    }

    // Layouts verified against libva 2.23.0 (`va/va.h`) on LP64 Linux.
    const _: () = {
        assert!(size_of::<VaConfigAttrib>() == 8);
        assert!(size_of::<VaGenericValue>() == 16);
        assert!(size_of::<VaSurfaceAttrib>() == 24);
        assert!(offset_of!(VaSurfaceAttrib, flags) == 4);
        assert!(offset_of!(VaSurfaceAttrib, value) == 8);

        assert!(size_of::<VaPictureH264>() == 36);
        assert!(offset_of!(VaPictureH264, bottom_field_order_cnt) == 16);
        assert!(offset_of!(VaPictureH264, va_reserved) == 20);

        assert!(size_of::<VaPictureParameterBufferH264>() == 672);
        assert!(offset_of!(VaPictureParameterBufferH264, picture_width_in_mbs_minus1) == 612);
        assert!(offset_of!(VaPictureParameterBufferH264, seq_fields) == 620);
        assert!(offset_of!(VaPictureParameterBufferH264, pic_init_qp_minus26) == 628);
        assert!(offset_of!(VaPictureParameterBufferH264, pic_fields) == 632);
        assert!(offset_of!(VaPictureParameterBufferH264, frame_num) == 636);
        assert!(offset_of!(VaPictureParameterBufferH264, va_reserved) == 640);

        assert!(size_of::<VaIqMatrixBufferH264>() == 240);
        assert!(offset_of!(VaIqMatrixBufferH264, scaling_list_8x8) == 96);
        assert!(offset_of!(VaIqMatrixBufferH264, va_reserved) == 224);

        assert!(size_of::<VaSliceParameterBufferH264>() == 3128);
        assert!(offset_of!(VaSliceParameterBufferH264, slice_beta_offset_div2) == 24);
        assert!(offset_of!(VaSliceParameterBufferH264, ref_pic_list0) == 28);
        assert!(offset_of!(VaSliceParameterBufferH264, ref_pic_list1) == 1180);
        assert!(offset_of!(VaSliceParameterBufferH264, luma_log2_weight_denom) == 2332);
        assert!(offset_of!(VaSliceParameterBufferH264, luma_weight_l0) == 2336);
        assert!(offset_of!(VaSliceParameterBufferH264, chroma_weight_l0_flag) == 2464);
        assert!(offset_of!(VaSliceParameterBufferH264, chroma_weight_l0) == 2466);
        assert!(offset_of!(VaSliceParameterBufferH264, luma_weight_l1_flag) == 2722);
        assert!(offset_of!(VaSliceParameterBufferH264, luma_weight_l1) == 2724);
        assert!(offset_of!(VaSliceParameterBufferH264, chroma_weight_l1_flag) == 2852);
        assert!(offset_of!(VaSliceParameterBufferH264, chroma_weight_l1) == 2854);
        assert!(offset_of!(VaSliceParameterBufferH264, va_reserved) == 3112);

        assert!(size_of::<VaImageFormat>() == 48);
        assert!(offset_of!(VaImageFormat, va_reserved) == 32);

        assert!(size_of::<VaImage>() == 120);
        assert!(offset_of!(VaImage, format) == 4);
        assert!(offset_of!(VaImage, buf) == 52);
        assert!(offset_of!(VaImage, width) == 56);
        assert!(offset_of!(VaImage, data_size) == 60);
        assert!(offset_of!(VaImage, pitches) == 68);
        assert!(offset_of!(VaImage, offsets) == 80);
        assert!(offset_of!(VaImage, va_reserved) == 104);

        // Layouts verified against libva 2.23.0 (`va/va.h`, `va/va_dec_hevc.h`) on LP64 Linux.
        assert!(size_of::<VaPictureHevc>() == 28);
        assert!(offset_of!(VaPictureHevc, pic_order_cnt) == 4);
        assert!(offset_of!(VaPictureHevc, flags) == 8);
        assert!(offset_of!(VaPictureHevc, va_reserved) == 12);

        assert!(size_of::<VaPictureParameterBufferHevc>() == 604);
        assert!(offset_of!(VaPictureParameterBufferHevc, reference_frames) == 28);
        assert!(offset_of!(VaPictureParameterBufferHevc, pic_width_in_luma_samples) == 448);
        assert!(offset_of!(VaPictureParameterBufferHevc, pic_fields) == 452);
        assert!(
            offset_of!(
                VaPictureParameterBufferHevc,
                sps_max_dec_pic_buffering_minus1
            ) == 456
        );
        assert!(offset_of!(VaPictureParameterBufferHevc, column_width_minus1) == 476);
        assert!(offset_of!(VaPictureParameterBufferHevc, row_height_minus1) == 514);
        assert!(offset_of!(VaPictureParameterBufferHevc, slice_parsing_fields) == 556);
        assert!(
            offset_of!(
                VaPictureParameterBufferHevc,
                log2_max_pic_order_cnt_lsb_minus4
            ) == 560
        );
        assert!(offset_of!(VaPictureParameterBufferHevc, st_rps_bits) == 568);
        assert!(offset_of!(VaPictureParameterBufferHevc, va_reserved) == 572);

        assert!(size_of::<VaIqMatrixBufferHevc>() == 1016);
        assert!(offset_of!(VaIqMatrixBufferHevc, scaling_list_8x8) == 96);
        assert!(offset_of!(VaIqMatrixBufferHevc, scaling_list_16x16) == 480);
        assert!(offset_of!(VaIqMatrixBufferHevc, scaling_list_32x32) == 864);
        assert!(offset_of!(VaIqMatrixBufferHevc, scaling_list_dc_16x16) == 992);
        assert!(offset_of!(VaIqMatrixBufferHevc, scaling_list_dc_32x32) == 998);
        assert!(offset_of!(VaIqMatrixBufferHevc, va_reserved) == 1000);

        assert!(size_of::<VaSliceParameterBufferHevc>() == 264);
        assert!(offset_of!(VaSliceParameterBufferHevc, ref_pic_list) == 20);
        assert!(offset_of!(VaSliceParameterBufferHevc, long_slice_flags) == 52);
        assert!(offset_of!(VaSliceParameterBufferHevc, collocated_ref_idx) == 56);
        assert!(offset_of!(VaSliceParameterBufferHevc, luma_log2_weight_denom) == 64);
        assert!(offset_of!(VaSliceParameterBufferHevc, delta_luma_weight_l0) == 66);
        assert!(offset_of!(VaSliceParameterBufferHevc, chroma_offset_l0) == 126);
        assert!(offset_of!(VaSliceParameterBufferHevc, delta_luma_weight_l1) == 156);
        assert!(offset_of!(VaSliceParameterBufferHevc, five_minus_max_num_merge_cand) == 246);
        assert!(offset_of!(VaSliceParameterBufferHevc, num_entry_point_offsets) == 248);
        assert!(offset_of!(VaSliceParameterBufferHevc, slice_data_num_emu_prevn_bytes) == 252);
        assert!(offset_of!(VaSliceParameterBufferHevc, va_reserved) == 256);
    };

    // ---------------------------------------------------------------------------------------
    // Dynamic library table (loaded strictly via `DynLib::open_system_library`)
    // ---------------------------------------------------------------------------------------

    struct VaApiFns {
        _libva: DynLib,
        _libva_drm: DynLib,
        get_display_drm: unsafe extern "C" fn(c_int) -> VaDisplay,
        initialize: unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> VaStatus,
        terminate: unsafe extern "C" fn(VaDisplay) -> VaStatus,
        set_info_callback: Option<
            unsafe extern "C" fn(
                VaDisplay,
                Option<VaMessageCallback>,
                *mut c_void,
            ) -> Option<VaMessageCallback>,
        >,
        set_error_callback: Option<
            unsafe extern "C" fn(
                VaDisplay,
                Option<VaMessageCallback>,
                *mut c_void,
            ) -> Option<VaMessageCallback>,
        >,
        error_str: Option<unsafe extern "C" fn(VaStatus) -> *const c_char>,
        query_vendor_string: unsafe extern "C" fn(VaDisplay) -> *const c_char,
        query_config_entrypoints:
            unsafe extern "C" fn(VaDisplay, c_int, *mut c_int, *mut c_int) -> VaStatus,
        create_config: unsafe extern "C" fn(
            VaDisplay,
            c_int,
            c_int,
            *mut VaConfigAttrib,
            c_int,
            *mut VaConfigId,
        ) -> VaStatus,
        destroy_config: unsafe extern "C" fn(VaDisplay, VaConfigId) -> VaStatus,
        query_surface_attributes: unsafe extern "C" fn(
            VaDisplay,
            VaConfigId,
            *mut VaSurfaceAttrib,
            *mut c_uint,
        ) -> VaStatus,
        create_surfaces: unsafe extern "C" fn(
            VaDisplay,
            c_uint,
            c_uint,
            c_uint,
            *mut VaSurfaceId,
            c_uint,
            *mut VaSurfaceAttrib,
            c_uint,
        ) -> VaStatus,
        destroy_surfaces: unsafe extern "C" fn(VaDisplay, *mut VaSurfaceId, c_int) -> VaStatus,
        create_context: unsafe extern "C" fn(
            VaDisplay,
            VaConfigId,
            c_int,
            c_int,
            c_int,
            *mut VaSurfaceId,
            c_int,
            *mut VaContextId,
        ) -> VaStatus,
        destroy_context: unsafe extern "C" fn(VaDisplay, VaContextId) -> VaStatus,
        create_buffer: unsafe extern "C" fn(
            VaDisplay,
            VaContextId,
            c_int,
            c_uint,
            c_uint,
            *mut c_void,
            *mut VaBufferId,
        ) -> VaStatus,
        destroy_buffer: unsafe extern "C" fn(VaDisplay, VaBufferId) -> VaStatus,
        begin_picture: unsafe extern "C" fn(VaDisplay, VaContextId, VaSurfaceId) -> VaStatus,
        render_picture:
            unsafe extern "C" fn(VaDisplay, VaContextId, *mut VaBufferId, c_int) -> VaStatus,
        end_picture: unsafe extern "C" fn(VaDisplay, VaContextId) -> VaStatus,
        sync_surface: unsafe extern "C" fn(VaDisplay, VaSurfaceId) -> VaStatus,
        query_image_formats:
            unsafe extern "C" fn(VaDisplay, *mut VaImageFormat, *mut c_int) -> VaStatus,
        max_num_image_formats: unsafe extern "C" fn(VaDisplay) -> c_int,
        derive_image: unsafe extern "C" fn(VaDisplay, VaSurfaceId, *mut VaImage) -> VaStatus,
        create_image: unsafe extern "C" fn(
            VaDisplay,
            *mut VaImageFormat,
            c_int,
            c_int,
            *mut VaImage,
        ) -> VaStatus,
        destroy_image: unsafe extern "C" fn(VaDisplay, VaImageId) -> VaStatus,
        get_image: unsafe extern "C" fn(
            VaDisplay,
            VaSurfaceId,
            c_int,
            c_int,
            c_uint,
            c_uint,
            VaImageId,
        ) -> VaStatus,
        map_buffer: unsafe extern "C" fn(VaDisplay, VaBufferId, *mut *mut c_void) -> VaStatus,
        unmap_buffer: unsafe extern "C" fn(VaDisplay, VaBufferId) -> VaStatus,
    }

    // SAFETY: `VaApiFns` holds process-lifetime shared library handles and function pointers only.
    unsafe impl Send for VaApiFns {}
    // SAFETY: `VaApiFns` holds immutable process-lifetime shared library handles and function pointers only.
    unsafe impl Sync for VaApiFns {}

    unsafe extern "C" fn silent_va_msg(_user_context: *mut c_void, _message: *const c_char) {}

    impl VaApiFns {
        fn load() -> Result<Self, String> {
            let libva = DynLib::open_system_library("libva.so.2")
                .map_err(|e| format!("failed to load libva.so.2: {e}"))?;
            let libva_drm = DynLib::open_system_library("libva-drm.so.2")
                .map_err(|e| format!("failed to load libva-drm.so.2: {e}"))?;

            // SAFETY: Every symbol signature matches `va/va.h` and `va/va_drm.h` (libva 2.x).
            unsafe {
                Ok(Self {
                    get_display_drm: libva_drm
                        .symbol_str("vaGetDisplayDRM")
                        .map_err(|e| e.to_string())?,
                    initialize: libva
                        .symbol_str("vaInitialize")
                        .map_err(|e| e.to_string())?,
                    terminate: libva.symbol_str("vaTerminate").map_err(|e| e.to_string())?,
                    set_info_callback: libva.symbol_str("vaSetInfoCallback").ok(),
                    set_error_callback: libva.symbol_str("vaSetErrorCallback").ok(),
                    error_str: libva.symbol_str("vaErrorStr").ok(),
                    query_vendor_string: libva
                        .symbol_str("vaQueryVendorString")
                        .map_err(|e| e.to_string())?,
                    query_config_entrypoints: libva
                        .symbol_str("vaQueryConfigEntrypoints")
                        .map_err(|e| e.to_string())?,
                    create_config: libva
                        .symbol_str("vaCreateConfig")
                        .map_err(|e| e.to_string())?,
                    destroy_config: libva
                        .symbol_str("vaDestroyConfig")
                        .map_err(|e| e.to_string())?,
                    query_surface_attributes: libva
                        .symbol_str("vaQuerySurfaceAttributes")
                        .map_err(|e| e.to_string())?,
                    create_surfaces: libva
                        .symbol_str("vaCreateSurfaces")
                        .map_err(|e| e.to_string())?,
                    destroy_surfaces: libva
                        .symbol_str("vaDestroySurfaces")
                        .map_err(|e| e.to_string())?,
                    create_context: libva
                        .symbol_str("vaCreateContext")
                        .map_err(|e| e.to_string())?,
                    destroy_context: libva
                        .symbol_str("vaDestroyContext")
                        .map_err(|e| e.to_string())?,
                    create_buffer: libva
                        .symbol_str("vaCreateBuffer")
                        .map_err(|e| e.to_string())?,
                    destroy_buffer: libva
                        .symbol_str("vaDestroyBuffer")
                        .map_err(|e| e.to_string())?,
                    begin_picture: libva
                        .symbol_str("vaBeginPicture")
                        .map_err(|e| e.to_string())?,
                    render_picture: libva
                        .symbol_str("vaRenderPicture")
                        .map_err(|e| e.to_string())?,
                    end_picture: libva
                        .symbol_str("vaEndPicture")
                        .map_err(|e| e.to_string())?,
                    sync_surface: libva
                        .symbol_str("vaSyncSurface")
                        .map_err(|e| e.to_string())?,
                    query_image_formats: libva
                        .symbol_str("vaQueryImageFormats")
                        .map_err(|e| e.to_string())?,
                    max_num_image_formats: libva
                        .symbol_str("vaMaxNumImageFormats")
                        .map_err(|e| e.to_string())?,
                    derive_image: libva
                        .symbol_str("vaDeriveImage")
                        .map_err(|e| e.to_string())?,
                    create_image: libva
                        .symbol_str("vaCreateImage")
                        .map_err(|e| e.to_string())?,
                    destroy_image: libva
                        .symbol_str("vaDestroyImage")
                        .map_err(|e| e.to_string())?,
                    get_image: libva.symbol_str("vaGetImage").map_err(|e| e.to_string())?,
                    map_buffer: libva.symbol_str("vaMapBuffer").map_err(|e| e.to_string())?,
                    unmap_buffer: libva
                        .symbol_str("vaUnmapBuffer")
                        .map_err(|e| e.to_string())?,
                    _libva: libva,
                    _libva_drm: libva_drm,
                })
            }
        }

        fn status_text(&self, status: VaStatus) -> String {
            if let Some(f) = self.error_str {
                // SAFETY: `vaErrorStr` returns a static NUL-terminated string or null.
                let ptr = unsafe { f(status) };
                if !ptr.is_null() {
                    // SAFETY: Non-null static string from libva.
                    let msg = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
                    return format!("{msg} (status={status})");
                }
            }
            format!("VAStatus({status})")
        }
    }

    // ---------------------------------------------------------------------------------------
    // Cached runtime & hardware probe (scans /dev/dri/renderD128..=135)
    // ---------------------------------------------------------------------------------------

    #[derive(Debug, Clone)]
    struct H264Caps {
        render_node: String,
        vendor: String,
        va_major: i32,
        va_minor: i32,
        supported_profiles: Vec<c_int>,
        min_width: u32,
        max_width: u32,
        min_height: u32,
        max_height: u32,
        caps_from_driver: bool,
    }

    impl H264Caps {
        fn check_dimensions(&self, w: u32, h: u32) -> Result<(), CodecError> {
            if w < self.min_width
                || h < self.min_height
                || w > self.max_width
                || h > self.max_height
            {
                return Err(CodecError::UnsupportedProfile(format!(
                    "H.264 {w}x{h} outside vaQuerySurfaceAttributes caps ({}x{}..={}x{}) on {}",
                    self.min_width,
                    self.min_height,
                    self.max_width,
                    self.max_height,
                    self.render_node
                )));
            }
            Ok(())
        }

        fn choose_profile(&self, sps: &Sps) -> Result<c_int, CodecError> {
            let candidates: &[c_int] = match sps.profile_idc {
                66 => {
                    if (sps.constraint_set_flags & 0x40) != 0 {
                        &[
                            VA_PROFILE_H264_CONSTRAINED_BASELINE,
                            VA_PROFILE_H264_MAIN,
                            VA_PROFILE_H264_HIGH,
                            VA_PROFILE_H264_BASELINE,
                        ]
                    } else {
                        &[
                            VA_PROFILE_H264_BASELINE,
                            VA_PROFILE_H264_CONSTRAINED_BASELINE,
                            VA_PROFILE_H264_MAIN,
                            VA_PROFILE_H264_HIGH,
                        ]
                    }
                }
                77 => &[VA_PROFILE_H264_MAIN, VA_PROFILE_H264_HIGH],
                100 => &[VA_PROFILE_H264_HIGH],
                _ => &[VA_PROFILE_H264_HIGH, VA_PROFILE_H264_MAIN],
            };
            candidates
                .iter()
                .copied()
                .find(|p| self.supported_profiles.contains(p))
                .ok_or_else(|| {
                    CodecError::UnsupportedProfile(format!(
                        "H.264 profile_idc={} is not supported on VA-API device {}",
                        sps.profile_idc, self.render_node
                    ))
                })
        }
    }

    #[derive(Debug, Clone)]
    struct HevcCaps {
        render_node: String,
        vendor: String,
        va_major: i32,
        va_minor: i32,
        min_width: u32,
        max_width: u32,
        min_height: u32,
        max_height: u32,
        caps_from_driver: bool,
    }

    impl HevcCaps {
        fn check_dimensions(&self, w: u32, h: u32) -> Result<(), CodecError> {
            if w < self.min_width
                || h < self.min_height
                || w > self.max_width
                || h > self.max_height
            {
                return Err(CodecError::UnsupportedProfile(format!(
                    "HEVC {w}x{h} outside vaQuerySurfaceAttributes caps ({}x{}..={}x{}) on {}",
                    self.min_width,
                    self.min_height,
                    self.max_width,
                    self.max_height,
                    self.render_node
                )));
            }
            Ok(())
        }
    }

    enum VaRuntime {
        MissingLibrary(String),
        NoHardware(String),
        UnsupportedProfile(String),
        Ready {
            fns: Box<VaApiFns>,
            h264: Option<H264Caps>,
            hevc: Option<HevcCaps>,
        },
    }

    static VA_RUNTIME: OnceLock<VaRuntime> = OnceLock::new();

    struct OwnedDisplay<'a> {
        fns: &'a VaApiFns,
        dpy: VaDisplay,
        _file: File,
    }

    impl<'a> OwnedDisplay<'a> {
        fn open(fns: &'a VaApiFns, dev_path: &str) -> Result<(Self, i32, i32), String> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(dev_path)
                .or_else(|_| File::open(dev_path))
                .map_err(|e| format!("open {dev_path}: {e}"))?;

            // SAFETY: `file.as_raw_fd()` is an open DRM render node descriptor.
            let dpy = unsafe { (fns.get_display_drm)(file.as_raw_fd()) };
            if dpy.is_null() {
                return Err(format!("vaGetDisplayDRM({dev_path}) returned null"));
            }
            // Silence libva driver probe chatter on non-VA nodes (e.g. NVIDIA renderD129).
            if let Some(cb) = fns.set_info_callback {
                // SAFETY: `dpy` is a valid non-null `VADisplay` before `vaInitialize`.
                unsafe {
                    let _ = cb(dpy, Some(silent_va_msg), null_mut());
                }
            }
            if let Some(cb) = fns.set_error_callback {
                // SAFETY: `dpy` is a valid non-null `VADisplay` before `vaInitialize`.
                unsafe {
                    let _ = cb(dpy, Some(silent_va_msg), null_mut());
                }
            }
            let mut major: c_int = 0;
            let mut minor: c_int = 0;
            // SAFETY: `dpy` is non-null from `vaGetDisplayDRM`; `major`/`minor` are valid out-params.
            let st = unsafe { (fns.initialize)(dpy, &mut major, &mut minor) };
            if st != VA_STATUS_SUCCESS {
                // SAFETY: Release uninitialized display handle before dropping `file`.
                unsafe {
                    let _ = (fns.terminate)(dpy);
                }
                return Err(format!(
                    "vaInitialize({dev_path}) failed: {}",
                    fns.status_text(st)
                ));
            }
            Ok((
                Self {
                    fns,
                    dpy,
                    _file: file,
                },
                major,
                minor,
            ))
        }
    }

    impl Drop for OwnedDisplay<'_> {
        fn drop(&mut self) {
            if !self.dpy.is_null() {
                // SAFETY: `self.dpy` was initialized via `vaInitialize` and `_file` is still open.
                unsafe {
                    let _ = (self.fns.terminate)(self.dpy);
                }
                self.dpy = null_mut();
            }
        }
    }

    fn query_surface_caps(
        fns: &VaApiFns,
        dpy: VaDisplay,
        profile: c_int,
    ) -> Option<(u32, u32, u32, u32, bool)> {
        let mut rt_attr = VaConfigAttrib {
            attrib_type: VA_CONFIG_ATTRIB_RT_FORMAT,
            value: VA_RT_FORMAT_YUV420,
        };
        let mut cfg_id: VaConfigId = VA_INVALID_ID;
        // SAFETY: Creates a temporary H.264 VLD config to query surface attributes.
        let rc = unsafe {
            (fns.create_config)(
                dpy,
                profile,
                VA_ENTRYPOINT_VLD,
                &mut rt_attr,
                1,
                &mut cfg_id,
            )
        };
        if rc != VA_STATUS_SUCCESS {
            return None;
        }
        let mut num_attrs: c_uint = 0;
        // SAFETY: First call with null pointer retrieves required attribute count.
        let _ = unsafe { (fns.query_surface_attributes)(dpy, cfg_id, null_mut(), &mut num_attrs) };
        let mut min_w = 16_u32;
        let mut max_w = 4096_u32;
        let mut min_h = 16_u32;
        let mut max_h = 4096_u32;
        let mut queried = false;
        if num_attrs > 0 && num_attrs <= 512 {
            let mut attrs = vec![VaSurfaceAttrib::zeroed(); num_attrs as usize];
            // SAFETY: `attrs` has length `num_attrs`.
            let rc2 = unsafe {
                (fns.query_surface_attributes)(dpy, cfg_id, attrs.as_mut_ptr(), &mut num_attrs)
            };
            if rc2 == VA_STATUS_SUCCESS {
                for a in attrs.iter().take(num_attrs as usize) {
                    if a.value.value_type != VA_GENERIC_VALUE_TYPE_INTEGER {
                        continue;
                    }
                    // SAFETY: `value_type == VA_GENERIC_VALUE_TYPE_INTEGER` selects `value.i`.
                    let v = unsafe { a.value.value.i };
                    if v <= 0 {
                        continue;
                    }
                    match a.attrib_type {
                        VA_SURFACE_ATTRIB_MIN_WIDTH => {
                            min_w = v as u32;
                            queried = true;
                        }
                        VA_SURFACE_ATTRIB_MAX_WIDTH => {
                            max_w = v as u32;
                            queried = true;
                        }
                        VA_SURFACE_ATTRIB_MIN_HEIGHT => {
                            min_h = v as u32;
                            queried = true;
                        }
                        VA_SURFACE_ATTRIB_MAX_HEIGHT => {
                            max_h = v as u32;
                            queried = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        // SAFETY: Destroy temporary config created above.
        unsafe {
            let _ = (fns.destroy_config)(dpy, cfg_id);
        }
        Some((min_w, max_w, min_h, max_h, queried))
    }

    fn has_vld_entrypoint(fns: &VaApiFns, dpy: VaDisplay, profile: c_int) -> bool {
        let mut entrypoints = [0_i32; 32];
        let mut num_ep: c_int = 0;
        // SAFETY: `entrypoints` holds up to 32 `VAEntrypoint` entries.
        let rc = unsafe {
            (fns.query_config_entrypoints)(dpy, profile, entrypoints.as_mut_ptr(), &mut num_ep)
        };
        if rc == VA_STATUS_SUCCESS && num_ep > 0 {
            let count = (num_ep as usize).min(entrypoints.len());
            entrypoints[..count].contains(&VA_ENTRYPOINT_VLD)
        } else {
            false
        }
    }

    fn runtime() -> &'static VaRuntime {
        VA_RUNTIME.get_or_init(|| {
            let fns = match VaApiFns::load() {
                Ok(f) => f,
                Err(msg) => return VaRuntime::MissingLibrary(msg),
            };

            let mut any_render_node = false;
            let mut any_va_display = false;
            let mut last_err = String::new();
            let mut h264_caps: Option<H264Caps> = None;
            let mut hevc_caps: Option<HevcCaps> = None;

            for idx in 128..=135 {
                let node_name = format!("renderD{idx}");
                let dev_path = format!("/dev/dri/{node_name}");
                if !std::path::Path::new(&dev_path).exists() {
                    continue;
                }
                any_render_node = true;
                // Skip NVIDIA render nodes (`0x10de`) explicitly: NVIDIA GPUs are served by the
                // dedicated NVDEC backend, and probing them through VA-API must not initialize
                // `nvidia-vaapi-driver` or poke a GPU that may be unavailable.
                let vendor_path = format!("/sys/class/drm/{node_name}/device/vendor");
                if let Ok(pci_vendor) = std::fs::read_to_string(&vendor_path)
                    && pci_vendor.trim().eq_ignore_ascii_case("0x10de")
                {
                    last_err = format!("skipped NVIDIA render node {dev_path} (vendor 0x10de)");
                    continue;
                }
                let (display, va_major, va_minor) = match OwnedDisplay::open(&fns, &dev_path) {
                    Ok(ok) => ok,
                    Err(e) => {
                        last_err = e;
                        continue;
                    }
                };
                any_va_display = true;

                // SAFETY: `display.dpy` is initialized; returns static NUL-terminated string or null.
                let vendor_ptr = unsafe { (fns.query_vendor_string)(display.dpy) };
                let vendor = if vendor_ptr.is_null() {
                    "unknown".to_string()
                } else {
                    // SAFETY: Non-null NUL-terminated vendor string from libva.
                    unsafe { CStr::from_ptr(vendor_ptr) }
                        .to_string_lossy()
                        .trim()
                        .to_string()
                };

                if h264_caps.is_none() {
                    let mut supported_profiles = Vec::new();
                    for profile in [
                        VA_PROFILE_H264_HIGH,
                        VA_PROFILE_H264_MAIN,
                        VA_PROFILE_H264_CONSTRAINED_BASELINE,
                        VA_PROFILE_H264_BASELINE,
                    ] {
                        if has_vld_entrypoint(&fns, display.dpy, profile) {
                            supported_profiles.push(profile);
                        }
                    }
                    if !supported_profiles.is_empty() {
                        let (min_width, max_width, min_height, max_height, caps_from_driver) =
                            query_surface_caps(&fns, display.dpy, supported_profiles[0])
                                .unwrap_or((16, 4096, 16, 4096, false));
                        h264_caps = Some(H264Caps {
                            render_node: dev_path.clone(),
                            vendor: vendor.clone(),
                            va_major,
                            va_minor,
                            supported_profiles,
                            min_width,
                            max_width,
                            min_height,
                            max_height,
                            caps_from_driver,
                        });
                    }
                }

                if hevc_caps.is_none()
                    && has_vld_entrypoint(&fns, display.dpy, VA_PROFILE_HEVC_MAIN)
                {
                    let (min_width, max_width, min_height, max_height, caps_from_driver) =
                        query_surface_caps(&fns, display.dpy, VA_PROFILE_HEVC_MAIN)
                            .unwrap_or((64, 4096, 64, 4096, false));
                    hevc_caps = Some(HevcCaps {
                        render_node: dev_path,
                        vendor,
                        va_major,
                        va_minor,
                        min_width,
                        max_width,
                        min_height,
                        max_height,
                        caps_from_driver,
                    });
                }

                drop(display);
                if h264_caps.is_some() && hevc_caps.is_some() {
                    break;
                }
            }

            if h264_caps.is_some() || hevc_caps.is_some() {
                return VaRuntime::Ready {
                    fns: Box::new(fns),
                    h264: h264_caps,
                    hevc: hevc_caps,
                };
            }

            if !any_render_node {
                VaRuntime::NoHardware("no /dev/dri/renderD128..135 DRM render nodes found".into())
            } else if !any_va_display {
                VaRuntime::NoHardware(format!(
                    "no DRM render node initialized a VA-API driver ({last_err})"
                ))
            } else {
                VaRuntime::UnsupportedProfile(
                    "VA-API device initialized but does not expose H.264 or HEVC VAEntrypointVLD"
                        .into(),
                )
            }
        })
    }

    pub(super) fn probe_h264() -> BackendProbe {
        match runtime() {
            VaRuntime::Ready {
                h264: Some(h264), ..
            } => {
                let caps_suffix = if h264.caps_from_driver {
                    ""
                } else {
                    " [default caps]"
                };
                BackendProbe::available(
                    true,
                    format!("vaapi {}.{}", h264.va_major, h264.va_minor),
                    format!(
                        "{} ({}; H.264 VLD {}x{}..{}x{}{caps_suffix})",
                        h264.render_node,
                        h264.vendor,
                        h264.min_width,
                        h264.min_height,
                        h264.max_width,
                        h264.max_height
                    ),
                )
            }
            VaRuntime::Ready { h264: None, .. } => BackendProbe::unavailable(
                BackendStatus::UnsupportedProfile,
                "VA-API device does not expose H.264 VAEntrypointVLD",
            ),
            VaRuntime::MissingLibrary(detail) => {
                BackendProbe::unavailable(BackendStatus::MissingLibrary, detail)
            }
            VaRuntime::NoHardware(detail) => {
                BackendProbe::unavailable(BackendStatus::NoHardware, detail)
            }
            VaRuntime::UnsupportedProfile(detail) => {
                BackendProbe::unavailable(BackendStatus::UnsupportedProfile, detail)
            }
        }
    }

    pub(super) fn probe_hevc() -> BackendProbe {
        match runtime() {
            VaRuntime::Ready {
                hevc: Some(hevc), ..
            } => {
                let caps_suffix = if hevc.caps_from_driver {
                    ""
                } else {
                    " [default caps]"
                };
                BackendProbe::available(
                    true,
                    format!("vaapi {}.{}", hevc.va_major, hevc.va_minor),
                    format!(
                        "{} ({}; HEVC Main VLD {}x{}..{}x{}{caps_suffix})",
                        hevc.render_node,
                        hevc.vendor,
                        hevc.min_width,
                        hevc.min_height,
                        hevc.max_width,
                        hevc.max_height
                    ),
                )
            }
            VaRuntime::Ready { hevc: None, .. } => BackendProbe::unavailable(
                BackendStatus::UnsupportedProfile,
                "VA-API device does not expose HEVC Main VAEntrypointVLD",
            ),
            VaRuntime::MissingLibrary(detail) => {
                BackendProbe::unavailable(BackendStatus::MissingLibrary, detail)
            }
            VaRuntime::NoHardware(detail) => {
                BackendProbe::unavailable(BackendStatus::NoHardware, detail)
            }
            VaRuntime::UnsupportedProfile(detail) => {
                BackendProbe::unavailable(BackendStatus::UnsupportedProfile, detail)
            }
        }
    }

    pub(super) fn create_h264(
        config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        let (fns, caps) = match runtime() {
            VaRuntime::Ready {
                fns,
                h264: Some(h264),
                ..
            } => (fns.as_ref(), h264),
            VaRuntime::Ready { h264: None, .. } => {
                return Err(CodecError::UnsupportedProfile(
                    "VA-API device does not expose H.264 VAEntrypointVLD".into(),
                ));
            }
            VaRuntime::MissingLibrary(detail)
            | VaRuntime::NoHardware(detail)
            | VaRuntime::UnsupportedProfile(detail) => {
                return Err(CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: detail.clone(),
                });
            }
        };

        if config.width > 0 && config.height > 0 {
            caps.check_dimensions(config.width, config.height)?;
        }

        let extradata = H264Extradata::parse(&config.extradata)?;
        let (display, _, _) = OwnedDisplay::open(fns, &caps.render_node).map_err(|detail| {
            CodecError::BackendFailed {
                backend: CodecBackendId::VaApi,
                detail,
            }
        })?;

        let mut decoder = VaApiH264Decoder {
            fns,
            caps,
            display,
            limits: config.limits,
            extradata,
            sps_table: std::array::from_fn(|_| None),
            pps_table: std::array::from_fn(|_| None),
            dpb: H264Dpb::default(),
            session: None,
            ready_frames: VecDeque::new(),
            frame_pool: Vec::new(),
            frames_produced: 0,
            pending_pic: None,
        };

        // Pre-populate SPS/PPS from out-of-band extradata (if any).
        let param_nals = decoder.extradata.param_nals.clone();
        for nal in &param_nals {
            decoder.ingest_param_nal(nal)?;
        }

        Ok(Box::new(decoder))
    }

    pub(super) fn create_hevc(
        config: &VideoStreamConfig,
    ) -> Result<Box<dyn VideoDecoder>, CodecError> {
        let (fns, caps) = match runtime() {
            VaRuntime::Ready {
                fns,
                hevc: Some(hevc),
                ..
            } => (fns.as_ref(), hevc),
            VaRuntime::Ready { hevc: None, .. } => {
                return Err(CodecError::UnsupportedProfile(
                    "VA-API device does not expose HEVC Main VAEntrypointVLD".into(),
                ));
            }
            VaRuntime::MissingLibrary(detail)
            | VaRuntime::NoHardware(detail)
            | VaRuntime::UnsupportedProfile(detail) => {
                return Err(CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: detail.clone(),
                });
            }
        };

        if config.width > 0 && config.height > 0 {
            caps.check_dimensions(config.width, config.height)?;
        }

        let extradata = HevcExtradata::parse(&config.extradata)?;
        let (display, _, _) = OwnedDisplay::open(fns, &caps.render_node).map_err(|detail| {
            CodecError::BackendFailed {
                backend: CodecBackendId::VaApi,
                detail,
            }
        })?;

        let mut decoder = VaApiHevcDecoder {
            fns,
            caps,
            display,
            limits: config.limits,
            extradata,
            vps_table: std::array::from_fn(|_| None),
            sps_table: std::array::from_fn(|_| None),
            pps_table: std::array::from_fn(|_| None),
            dpb: HevcDpb::default(),
            session: None,
            ready_frames: VecDeque::new(),
            frame_pool: Vec::new(),
            frames_produced: 0,
            pending_pic: None,
        };

        // Pre-populate VPS/SPS/PPS from out-of-band extradata (if any).
        let param_nals = decoder.extradata.param_nals.clone();
        for nal in &param_nals {
            decoder.ingest_param_nal(nal)?;
        }

        Ok(Box::new(decoder))
    }

    // ---------------------------------------------------------------------------------------
    // VA decode session (config + context + surface pool + optional readback VAImage)
    // ---------------------------------------------------------------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FrameGeometry {
        coded_width: u32,
        coded_height: u32,
        display_width: u32,
        display_height: u32,
        crop_left: u32,
        crop_top: u32,
    }

    impl FrameGeometry {
        const fn from_h264_sps(sps: &Sps) -> Self {
            Self {
                coded_width: sps.coded_width,
                coded_height: sps.coded_height,
                display_width: sps.display_width,
                display_height: sps.display_height,
                crop_left: sps.crop_left,
                crop_top: sps.crop_top,
            }
        }

        const fn from_hevc_sps(sps: &HevcSps) -> Self {
            Self {
                coded_width: sps.coded_width(),
                coded_height: sps.coded_height(),
                display_width: sps.display_width,
                display_height: sps.display_height,
                crop_left: sps.crop_left,
                crop_top: sps.crop_top,
            }
        }

        const fn crop_changed(self, other: Self) -> bool {
            self.display_width != other.display_width
                || self.display_height != other.display_height
                || self.crop_left != other.crop_left
                || self.crop_top != other.crop_top
        }
    }

    struct VaDecodeSession {
        profile: c_int,
        geom: FrameGeometry,
        config_id: VaConfigId,
        context_id: VaContextId,
        surfaces: Vec<VaSurfaceId>,
        readback_image: Option<VaImage>,
    }

    impl VaDecodeSession {
        fn create(
            fns: &VaApiFns,
            dpy: VaDisplay,
            profile: c_int,
            geom: FrameGeometry,
        ) -> Result<Self, CodecError> {
            let coded_width = geom.coded_width;
            let coded_height = geom.coded_height;
            let mut rt_attr = VaConfigAttrib {
                attrib_type: VA_CONFIG_ATTRIB_RT_FORMAT,
                value: VA_RT_FORMAT_YUV420,
            };
            let mut config_id: VaConfigId = VA_INVALID_ID;
            // SAFETY: Valid initialized `dpy`, `rt_attr` has length 1.
            let rc = unsafe {
                (fns.create_config)(
                    dpy,
                    profile,
                    VA_ENTRYPOINT_VLD,
                    &mut rt_attr,
                    1,
                    &mut config_id,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                return Err(va_err(fns, "vaCreateConfig", rc));
            }

            let mut surfaces = vec![VA_INVALID_SURFACE; SURFACE_POOL_SIZE];
            // SAFETY: Allocates `SURFACE_POOL_SIZE` YUV420 surfaces on `dpy`.
            let rc = unsafe {
                (fns.create_surfaces)(
                    dpy,
                    VA_RT_FORMAT_YUV420,
                    coded_width,
                    coded_height,
                    surfaces.as_mut_ptr(),
                    surfaces.len() as c_uint,
                    null_mut(),
                    0,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                // SAFETY: Destroy config created above on error.
                unsafe {
                    let _ = (fns.destroy_config)(dpy, config_id);
                }
                return Err(va_err(fns, "vaCreateSurfaces", rc));
            }

            let mut context_id: VaContextId = VA_INVALID_ID;
            // SAFETY: Creates decode context bound to `config_id` and `surfaces`.
            let rc = unsafe {
                (fns.create_context)(
                    dpy,
                    config_id,
                    coded_width as c_int,
                    coded_height as c_int,
                    VA_PROGRESSIVE,
                    surfaces.as_mut_ptr(),
                    surfaces.len() as c_int,
                    &mut context_id,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                // SAFETY: Release surfaces and config on error.
                unsafe {
                    let _ =
                        (fns.destroy_surfaces)(dpy, surfaces.as_mut_ptr(), surfaces.len() as c_int);
                    let _ = (fns.destroy_config)(dpy, config_id);
                }
                return Err(va_err(fns, "vaCreateContext", rc));
            }

            Ok(Self {
                profile,
                geom,
                config_id,
                context_id,
                surfaces,
                readback_image: None,
            })
        }

        fn copy_surface_to_frame(
            &mut self,
            fns: &VaApiFns,
            dpy: VaDisplay,
            surface_id: VaSurfaceId,
            geom: FrameGeometry,
            pts: i64,
            out: &mut VideoFrame,
        ) -> Result<(), CodecError> {
            // Fast path: try `vaDeriveImage` if it returns a directly copyable YUV 4:2:0 format.
            let mut derived = VaImage::zeroed();
            // SAFETY: `dpy` and `surface_id` are valid; `derived` is writable.
            let rc = unsafe { (fns.derive_image)(dpy, surface_id, &mut derived) };
            if rc == VA_STATUS_SUCCESS {
                let supported_fourcc = matches!(
                    derived.format.fourcc,
                    VA_FOURCC_NV12 | VA_FOURCC_I420 | VA_FOURCC_YV12
                );
                let copy_res = if supported_fourcc {
                    map_and_copy_va_image(fns, dpy, &derived, geom, pts, out)
                } else {
                    Err(CodecError::UnsupportedProfile(
                        "unsupported derived fourcc".into(),
                    ))
                };
                // SAFETY: Always destroy the derived image handle.
                unsafe {
                    let _ = (fns.destroy_image)(dpy, derived.image_id);
                }
                if copy_res.is_ok() {
                    return Ok(());
                }
            }

            // General path (handles tiled AMD/Intel GPU surfaces): `vaGetImage` into a cached VAImage.
            let image =
                self.ensure_readback_image(fns, dpy, geom.coded_width, geom.coded_height)?;
            // SAFETY: Copies decoded surface pixels into the linear staging `VAImage`.
            let rc = unsafe {
                (fns.get_image)(
                    dpy,
                    surface_id,
                    0,
                    0,
                    geom.coded_width,
                    geom.coded_height,
                    image.image_id,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                return Err(va_err(fns, "vaGetImage", rc));
            }
            map_and_copy_va_image(fns, dpy, &image, geom, pts, out)
        }

        fn ensure_readback_image(
            &mut self,
            fns: &VaApiFns,
            dpy: VaDisplay,
            coded_w: u32,
            coded_h: u32,
        ) -> Result<VaImage, CodecError> {
            if let Some(img) = self.readback_image
                && u32::from(img.width) == coded_w
                && u32::from(img.height) == coded_h
            {
                return Ok(img);
            }

            // SAFETY: Queries max number of supported VAImage formats on `dpy`.
            let max_fmts = unsafe { (fns.max_num_image_formats)(dpy) };
            if max_fmts <= 0 || max_fmts > 512 {
                return Err(CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: format!("vaMaxNumImageFormats returned invalid count {max_fmts}"),
                });
            }
            let mut fmts = vec![VaImageFormat::zeroed(); max_fmts as usize];
            let mut num_fmts: c_int = 0;
            // SAFETY: `fmts` has length `max_fmts`.
            let rc = unsafe { (fns.query_image_formats)(dpy, fmts.as_mut_ptr(), &mut num_fmts) };
            if rc != VA_STATUS_SUCCESS || num_fmts <= 0 {
                return Err(va_err(fns, "vaQueryImageFormats", rc));
            }
            let valid_fmts = &fmts[..(num_fmts as usize).min(fmts.len())];
            let mut chosen = [VA_FOURCC_NV12, VA_FOURCC_I420, VA_FOURCC_YV12]
                .into_iter()
                .find_map(|fcc| valid_fmts.iter().copied().find(|f| f.fourcc == fcc))
                .ok_or_else(|| {
                    CodecError::UnsupportedProfile(
                        "VA-API driver exposes no NV12/I420/YV12 VAImageFormat".into(),
                    )
                })?;

            let mut image = VaImage::zeroed();
            // SAFETY: Allocates linear staging `VAImage` on `dpy`.
            let rc = unsafe {
                (fns.create_image)(
                    dpy,
                    &mut chosen,
                    coded_w as c_int,
                    coded_h as c_int,
                    &mut image,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                return Err(va_err(fns, "vaCreateImage", rc));
            }

            if let Some(old) = self.readback_image.replace(image)
                && old.image_id != VA_INVALID_ID
            {
                // SAFETY: Destroy replaced staging image.
                unsafe {
                    let _ = (fns.destroy_image)(dpy, old.image_id);
                }
            }
            Ok(image)
        }

        fn destroy(&mut self, fns: &VaApiFns, dpy: VaDisplay) {
            if let Some(img) = self.readback_image.take()
                && img.image_id != VA_INVALID_ID
            {
                // SAFETY: `img.image_id` was created by `vaCreateImage` on `dpy`.
                unsafe {
                    let _ = (fns.destroy_image)(dpy, img.image_id);
                }
            }
            if self.context_id != VA_INVALID_ID {
                // SAFETY: `self.context_id` was created on `dpy`.
                unsafe {
                    let _ = (fns.destroy_context)(dpy, self.context_id);
                }
                self.context_id = VA_INVALID_ID;
            }
            if !self.surfaces.is_empty() {
                // SAFETY: `self.surfaces` were created on `dpy`.
                unsafe {
                    let _ = (fns.destroy_surfaces)(
                        dpy,
                        self.surfaces.as_mut_ptr(),
                        self.surfaces.len() as c_int,
                    );
                }
                self.surfaces.clear();
            }
            if self.config_id != VA_INVALID_ID {
                // SAFETY: `self.config_id` was created on `dpy`.
                unsafe {
                    let _ = (fns.destroy_config)(dpy, self.config_id);
                }
                self.config_id = VA_INVALID_ID;
            }
        }
    }

    struct PendingPicture {
        pts: i64,
        slices: Vec<(SliceHeader, Vec<u8>)>,
    }

    struct VaApiH264Decoder {
        fns: &'static VaApiFns,
        caps: &'static H264Caps,
        display: OwnedDisplay<'static>,
        limits: DecodeLimits,
        extradata: H264Extradata,
        sps_table: [Option<Sps>; 32],
        pps_table: [Option<Pps>; 256],
        dpb: H264Dpb,
        session: Option<VaDecodeSession>,
        ready_frames: VecDeque<VideoFrame>,
        frame_pool: Vec<VideoFrame>,
        frames_produced: u64,
        pending_pic: Option<PendingPicture>,
    }

    // SAFETY: `VaApiH264Decoder` owns its private DRM fd, `VADisplay`, VA context, surfaces,
    // and buffers exclusively; VA-API allows moving an exclusively owned display/context across
    // threads (`&mut self` enforces single-thread access at a time).
    unsafe impl Send for VaApiH264Decoder {}

    impl Drop for VaApiH264Decoder {
        fn drop(&mut self) {
            if let Some(mut sess) = self.session.take() {
                sess.destroy(self.fns, self.display.dpy);
            }
            // `self.display` drops next, calling `vaTerminate` and closing the DRM fd.
        }
    }

    impl VaApiH264Decoder {
        fn ingest_param_nal(&mut self, nal: &[u8]) -> Result<(), CodecError> {
            if nal.is_empty() || (nal[0] & 0x80) != 0 {
                return Err(CodecError::InvalidBitstream(
                    "empty NAL or non-zero forbidden_zero_bit".into(),
                ));
            }
            match nal[0] & 0x1F {
                7 => {
                    let sps = Sps::parse(nal)?;
                    let id = usize::from(sps.sps_id);
                    self.sps_table[id] = Some(sps);
                }
                8 => {
                    let pps = Pps::parse(nal, &self.sps_table)?;
                    let id = usize::from(pps.pps_id);
                    self.pps_table[id] = Some(pps);
                }
                _ => {}
            }
            Ok(())
        }

        fn ensure_session(&mut self, sps: &Sps) -> Result<(), CodecError> {
            if sps.chroma_format_idc != 1 {
                return Err(CodecError::UnsupportedProfile(format!(
                    "VA-API H.264 requires 4:2:0 chroma (chroma_format_idc=1), got {}",
                    sps.chroma_format_idc
                )));
            }
            if sps.bit_depth_luma_minus8 != 0 || sps.bit_depth_chroma_minus8 != 0 {
                return Err(CodecError::UnsupportedProfile(format!(
                    "VA-API H.264 8-bit decode does not support bit depth {} / {}",
                    8 + sps.bit_depth_luma_minus8,
                    8 + sps.bit_depth_chroma_minus8
                )));
            }

            // Enforce DecodeLimits on both display and coded geometry before any GPU allocation.
            self.limits
                .check_dimensions(sps.display_width, sps.display_height, 4)
                .map_err(CodecError::LimitsExceeded)?;
            self.limits
                .check_dimensions(sps.coded_width, sps.coded_height, 4)
                .map_err(CodecError::LimitsExceeded)?;

            // Enforce VA-API hardware surface dimension limits.
            self.caps
                .check_dimensions(sps.coded_width, sps.coded_height)?;

            let profile = self.caps.choose_profile(sps)?;
            let geom = FrameGeometry::from_h264_sps(sps);
            let needs_recreate = match &self.session {
                Some(s) => {
                    s.profile != profile
                        || s.geom.coded_width != geom.coded_width
                        || s.geom.coded_height != geom.coded_height
                }
                None => true,
            };
            if needs_recreate {
                if let Some(prev_geom) = self.session.as_ref().map(|s| s.geom) {
                    // Drain pending output pictures using the geometry the old session was built
                    // from (`prev_geom`), NOT `sps_table[id]`, which `push_packet` may already
                    // have overwritten when a mid-stream resolution change reuses the same `sps_id`.
                    // Note: if `readback_and_enqueue` hits `LimitsExceeded` part-way through
                    // draining once `max_frames` is reached, returning early leaves the old
                    // session alive until `Drop` (or a later recreate).
                    let remaining = self.dpb.drain_all_output();
                    for pic in remaining {
                        self.readback_and_enqueue(prev_geom, pic)?;
                    }
                    if let Some(mut old) = self.session.take() {
                        old.destroy(self.fns, self.display.dpy);
                    }
                }
                self.dpb.reset();
                let sess = VaDecodeSession::create(self.fns, self.display.dpy, profile, geom)?;
                self.session = Some(sess);
            } else if let Some(prev_geom) = self
                .session
                .as_ref()
                .filter(|s| s.geom.crop_changed(geom))
                .map(|s| s.geom)
            {
                let remaining = self.dpb.drain_all_output();
                for pic in remaining {
                    self.readback_and_enqueue(prev_geom, pic)?;
                }
                if let Some(sess) = self.session.as_mut() {
                    sess.geom = geom;
                }
            }
            Ok(())
        }

        fn allocate_surface_slot(&self) -> Result<usize, CodecError> {
            let sess = self
                .session
                .as_ref()
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API session not initialized".into(),
                })?;
            (0..sess.surfaces.len())
                .find(|&slot| !self.dpb.is_slot_in_use(slot))
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API surface pool exhausted".into(),
                })
        }

        fn decode_pending_picture(&mut self) -> Result<(), CodecError> {
            let Some(pic) = self.pending_pic.take() else {
                return Ok(());
            };
            if pic.slices.is_empty() {
                return Ok(());
            }

            let first_sh = &pic.slices[0].0;
            let pps = self.pps_table[usize::from(first_sh.pps_id)]
                .clone()
                .ok_or_else(|| {
                    CodecError::InvalidBitstream(format!("missing PPS {}", first_sh.pps_id))
                })?;
            let sps = self.sps_table[usize::from(pps.sps_id)]
                .clone()
                .ok_or_else(|| {
                    CodecError::InvalidBitstream(format!("missing SPS {}", pps.sps_id))
                })?;

            self.ensure_session(&sps)?;
            let slot = self.allocate_surface_slot()?;
            let (top_poc, bottom_poc) = self.dpb.compute_poc(&sps, first_sh);
            self.dpb.update_pic_nums(&sps, first_sh);

            let (target_surface, ctx_id, surfaces_snapshot) = {
                let sess = self.session.as_ref().expect("session initialized");
                (sess.surfaces[slot], sess.context_id, sess.surfaces.clone())
            };

            // Build VAPictureParameterBufferH264.
            let pic_param = build_pic_param(
                &sps,
                &pps,
                first_sh,
                &self.dpb,
                &surfaces_snapshot,
                target_surface,
                top_poc,
                bottom_poc,
            )?;

            // Build VAIQMatrixBufferH264.
            let iq_matrix = build_iq_matrix(pps.effective_scaling_matrices(&sps));

            let mut bufs: Vec<VaBufferId> = Vec::with_capacity(2 + pic.slices.len() * 2);
            let create_buf = |buf_type: c_int,
                              size: usize,
                              data: *const c_void|
             -> Result<VaBufferId, CodecError> {
                let mut id: VaBufferId = VA_INVALID_ID;
                let size_u32 = u32::try_from(size).map_err(|_| {
                    CodecError::InvalidBitstream("VA buffer size overflows u32".into())
                })?;
                // SAFETY: `self.display.dpy` and `ctx_id` are valid; `data` points to `size` readable bytes.
                let rc = unsafe {
                    (self.fns.create_buffer)(
                        self.display.dpy,
                        ctx_id,
                        buf_type,
                        size_u32,
                        1,
                        data.cast_mut(),
                        &mut id,
                    )
                };
                if rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaCreateBuffer", rc));
                }
                Ok(id)
            };

            let submit_result: Result<(), CodecError> = (|| {
                bufs.push(create_buf(
                    VA_BUFFER_TYPE_PICTURE_PARAM,
                    size_of::<VaPictureParameterBufferH264>(),
                    (&raw const pic_param).cast(),
                )?);
                bufs.push(create_buf(
                    VA_BUFFER_TYPE_IQ_MATRIX,
                    size_of::<VaIqMatrixBufferH264>(),
                    (&raw const iq_matrix).cast(),
                )?);

                let curr_poc = top_poc.min(bottom_poc);
                for (sh, raw_nal) in &pic.slices {
                    let (l0, l1) = self.dpb.build_ref_lists(&sps, sh, curr_poc);
                    let slice_param =
                        build_slice_param(sh, raw_nal.len(), &l0, &l1, &surfaces_snapshot)?;
                    bufs.push(create_buf(
                        VA_BUFFER_TYPE_SLICE_PARAM,
                        size_of::<VaSliceParameterBufferH264>(),
                        (&raw const slice_param).cast(),
                    )?);
                    bufs.push(create_buf(
                        VA_BUFFER_TYPE_SLICE_DATA,
                        raw_nal.len(),
                        raw_nal.as_ptr().cast(),
                    )?);
                }

                // SAFETY: Valid initialized display, context, and target surface.
                let rc =
                    unsafe { (self.fns.begin_picture)(self.display.dpy, ctx_id, target_surface) };
                if rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaBeginPicture", rc));
                }
                // SAFETY: `bufs` contains valid VA buffer IDs created for `ctx_id`.
                let render_rc = unsafe {
                    (self.fns.render_picture)(
                        self.display.dpy,
                        ctx_id,
                        bufs.as_mut_ptr(),
                        bufs.len() as c_int,
                    )
                };
                // Always close the picture bracket with `vaEndPicture`.
                // SAFETY: Matches `vaBeginPicture` above.
                let end_rc = unsafe { (self.fns.end_picture)(self.display.dpy, ctx_id) };
                if render_rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaRenderPicture", render_rc));
                }
                if end_rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaEndPicture", end_rc));
                }
                Ok(())
            })();

            for id in bufs {
                if id != VA_INVALID_ID {
                    // SAFETY: Destroy buffers created in this submission after `vaEndPicture`.
                    unsafe {
                        let _ = (self.fns.destroy_buffer)(self.display.dpy, id);
                    }
                }
            }
            submit_result?;

            let dpb_pic = DpbPic {
                surface_slot: slot,
                frame_num: first_sh.frame_num,
                pic_num: i32::from(first_sh.frame_num),
                long_term_frame_idx: None,
                top_poc,
                bottom_poc,
                pts: pic.pts,
                is_reference: first_sh.nal_ref_idc != 0,
                is_long_term: false,
                needs_output: true,
            };

            let ready_pics = self.dpb.commit_picture(&sps, first_sh, dpb_pic);
            let geom = FrameGeometry::from_h264_sps(&sps);
            for out_pic in ready_pics {
                self.readback_and_enqueue(geom, out_pic)?;
            }
            Ok(())
        }

        fn readback_and_enqueue(
            &mut self,
            geom: FrameGeometry,
            pic: DpbPic,
        ) -> Result<(), CodecError> {
            if self.frames_produced >= self.limits.max_frames {
                return Err(CodecError::LimitsExceeded(format!(
                    "decoded frame count exceeds DecodeLimits::max_frames ({})",
                    self.limits.max_frames
                )));
            }

            let sess = self
                .session
                .as_mut()
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API session missing during surface readback".into(),
                })?;
            let surface_id = sess.surfaces[pic.surface_slot];

            // SAFETY: `self.display.dpy` and `surface_id` are valid.
            let rc = unsafe { (self.fns.sync_surface)(self.display.dpy, surface_id) };
            if rc != VA_STATUS_SUCCESS {
                return Err(va_err(self.fns, "vaSyncSurface", rc));
            }

            let mut frame = self.frame_pool.pop().unwrap_or(VideoFrame {
                width: 0,
                height: 0,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
                pts: 0,
            });
            sess.copy_surface_to_frame(
                self.fns,
                self.display.dpy,
                surface_id,
                geom,
                pic.pts,
                &mut frame,
            )?;
            self.ready_frames.push_back(frame);
            self.frames_produced += 1;
            Ok(())
        }
    }

    impl VideoDecoder for VaApiH264Decoder {
        fn backend(&self) -> CodecBackendId {
            CodecBackendId::VaApi
        }

        /// Decodes one access unit per packet (matching the [`EncodedPacket`] / demuxer contract).
        ///
        /// Multiple pictures concatenated in a single packet are split at primary-picture
        /// boundaries; partial-AU Annex B chunks split across packets are not buffered across
        /// calls because `decode_pending_picture()` submits at packet end.
        fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError> {
            if pkt.data.is_empty() {
                return Ok(());
            }
            let nals = self.extradata.split_packet(pkt.data)?;
            for nal in nals {
                if nal.is_empty() {
                    continue;
                }
                if nal[0] & 0x80 != 0 {
                    return Err(CodecError::InvalidBitstream(
                        "H.264 NAL has non-zero forbidden_zero_bit".into(),
                    ));
                }
                let nal_type = nal[0] & 0x1F;
                match nal_type {
                    7 => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let sps = Sps::parse(nal)?;
                        self.limits
                            .check_dimensions(sps.display_width, sps.display_height, 4)
                            .map_err(CodecError::LimitsExceeded)?;
                        self.limits
                            .check_dimensions(sps.coded_width, sps.coded_height, 4)
                            .map_err(CodecError::LimitsExceeded)?;
                        let id = usize::from(sps.sps_id);
                        self.sps_table[id] = Some(sps);
                    }
                    8 => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let pps = Pps::parse(nal, &self.sps_table)?;
                        let id = usize::from(pps.pps_id);
                        self.pps_table[id] = Some(pps);
                    }
                    1..=5 => {
                        let sh = SliceHeader::parse(nal, &self.sps_table, &self.pps_table)?;
                        let starts_new = if let Some(pending) = &self.pending_pic {
                            let prev = &pending.slices[0].0;
                            let sps = self.sps_table[usize::from(sh.sps_id)].as_ref().ok_or_else(
                                || CodecError::InvalidBitstream("missing SPS for slice".into()),
                            )?;
                            prev.starts_new_picture(&sh, sps)
                        } else {
                            false
                        };
                        if starts_new {
                            self.decode_pending_picture()?;
                        }
                        let pending = self.pending_pic.get_or_insert_with(|| PendingPicture {
                            pts: pkt.pts,
                            slices: Vec::new(),
                        });
                        pending.slices.push((sh, nal.to_vec()));
                    }
                    // AUD, SEI, end-of-seq, end-of-stream, filler, etc.
                    _ => {}
                }
            }

            // Decode the access unit carried by this packet immediately (while keeping any
            // subsequent AU boundaries handled cleanly above).
            self.decode_pending_picture()?;
            Ok(())
        }

        fn pull_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError> {
            let Some(frame) = self.ready_frames.pop_front() else {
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
            self.frame_pool.push(frame);
            Ok(true)
        }

        fn flush(&mut self) -> Result<(), CodecError> {
            let mut res = self.decode_pending_picture();
            let remaining = self.dpb.drain_all_output();
            if res.is_ok()
                && !remaining.is_empty()
                && let Some(geom) = self.session.as_ref().map(|s| s.geom)
            {
                for pic in remaining {
                    if let Err(err) = self.readback_and_enqueue(geom, pic) {
                        res = Err(err);
                        break;
                    }
                }
            }
            self.dpb.reset();
            res
        }
    }

    // ---------------------------------------------------------------------------------------
    // VA-API HEVC Main 8-bit 4:2:0 decoder
    // ---------------------------------------------------------------------------------------

    struct PendingHevcPicture {
        pts: i64,
        slices: Vec<(HevcSliceHeader, Vec<u8>)>,
    }

    struct VaApiHevcDecoder {
        fns: &'static VaApiFns,
        caps: &'static HevcCaps,
        display: OwnedDisplay<'static>,
        limits: DecodeLimits,
        extradata: HevcExtradata,
        vps_table: [Option<HevcVps>; 16],
        sps_table: [Option<HevcSps>; 16],
        pps_table: [Option<HevcPps>; 64],
        dpb: HevcDpb,
        session: Option<VaDecodeSession>,
        ready_frames: VecDeque<VideoFrame>,
        frame_pool: Vec<VideoFrame>,
        frames_produced: u64,
        pending_pic: Option<PendingHevcPicture>,
    }

    // SAFETY: `VaApiHevcDecoder` owns its private DRM fd, `VADisplay`, VA context, surfaces,
    // and buffers exclusively; `&mut self` enforces single-thread access at a time.
    unsafe impl Send for VaApiHevcDecoder {}

    impl Drop for VaApiHevcDecoder {
        fn drop(&mut self) {
            if let Some(mut sess) = self.session.take() {
                sess.destroy(self.fns, self.display.dpy);
            }
        }
    }

    impl VaApiHevcDecoder {
        fn ingest_param_nal(&mut self, nal: &[u8]) -> Result<(), CodecError> {
            let hdr = HevcNalHeader::parse(nal)?;
            match hdr.nal_unit_type {
                NAL_VPS => {
                    let vps = HevcVps::parse(nal)?;
                    let id = usize::from(vps.vps_id);
                    self.vps_table[id] = Some(vps);
                }
                NAL_SPS => {
                    let sps = HevcSps::parse(nal)?;
                    sps.check_vaapi_main_8bit()?;
                    let id = usize::from(sps.sps_id);
                    self.sps_table[id] = Some(sps);
                }
                NAL_PPS => {
                    let pps = HevcPps::parse(nal)?;
                    pps.check_vaapi_main_8bit()?;
                    let id = usize::from(pps.pps_id);
                    self.pps_table[id] = Some(pps);
                }
                _ => {}
            }
            Ok(())
        }

        fn ensure_session(&mut self, sps: &HevcSps) -> Result<(), CodecError> {
            sps.check_vaapi_main_8bit()?;

            self.limits
                .check_dimensions(sps.display_width, sps.display_height, 4)
                .map_err(CodecError::LimitsExceeded)?;
            self.limits
                .check_dimensions(sps.coded_width(), sps.coded_height(), 4)
                .map_err(CodecError::LimitsExceeded)?;
            self.caps
                .check_dimensions(sps.coded_width(), sps.coded_height())?;

            let geom = FrameGeometry::from_hevc_sps(sps);
            let needs_recreate = match &self.session {
                Some(s) => {
                    s.profile != VA_PROFILE_HEVC_MAIN
                        || s.geom.coded_width != geom.coded_width
                        || s.geom.coded_height != geom.coded_height
                }
                None => true,
            };
            if needs_recreate {
                if let Some(prev_geom) = self.session.as_ref().map(|s| s.geom) {
                    // Drain pending output pictures using the geometry the old session was built
                    // from (`prev_geom`), NOT `sps_table[id]`, which `push_packet` may already
                    // have overwritten when a mid-stream resolution change reuses the same `sps_id`.
                    // Note: if `readback_and_enqueue` hits `LimitsExceeded` part-way through
                    // draining once `max_frames` is reached, returning early leaves the old
                    // session alive until `Drop` (or a later recreate).
                    let remaining = self.dpb.drain_all_output();
                    for pic in remaining {
                        self.readback_and_enqueue(prev_geom, pic)?;
                    }
                    if let Some(mut old) = self.session.take() {
                        old.destroy(self.fns, self.display.dpy);
                    }
                }
                self.dpb.reset();
                let sess = VaDecodeSession::create(
                    self.fns,
                    self.display.dpy,
                    VA_PROFILE_HEVC_MAIN,
                    geom,
                )?;
                self.session = Some(sess);
            } else if let Some(prev_geom) = self
                .session
                .as_ref()
                .filter(|s| s.geom.crop_changed(geom))
                .map(|s| s.geom)
            {
                let remaining = self.dpb.drain_all_output();
                for pic in remaining {
                    self.readback_and_enqueue(prev_geom, pic)?;
                }
                if let Some(sess) = self.session.as_mut() {
                    sess.geom = geom;
                }
            }
            Ok(())
        }

        fn allocate_surface_slot(&self) -> Result<usize, CodecError> {
            let sess = self
                .session
                .as_ref()
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API HEVC session not initialized".into(),
                })?;
            (0..sess.surfaces.len())
                .find(|&slot| !self.dpb.is_slot_in_use(slot))
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API HEVC surface pool exhausted".into(),
                })
        }

        fn decode_pending_picture(&mut self) -> Result<(), CodecError> {
            let Some(pic) = self.pending_pic.take() else {
                return Ok(());
            };
            if pic.slices.is_empty() {
                return Ok(());
            }

            let first_sh = &pic.slices[0].0;
            let pps = self.pps_table[usize::from(first_sh.pps_id)]
                .clone()
                .ok_or_else(|| {
                    CodecError::InvalidBitstream(format!("missing HEVC PPS {}", first_sh.pps_id))
                })?;
            let sps = self.sps_table[usize::from(pps.sps_id)]
                .clone()
                .ok_or_else(|| {
                    CodecError::InvalidBitstream(format!("missing HEVC SPS {}", pps.sps_id))
                })?;
            pps.check_vaapi_main_8bit()?;

            // ITU-T H.265 8.1.3: Skip RASL pictures associated with an IRAP picture that has
            // `NoRaslOutputFlag == 1` (first picture, after EOS/EOB, after flush/seek, or BLA)
            // so we never decode or output frames with missing pre-IRAP references.
            if self.dpb.should_skip_picture(first_sh) {
                return Ok(());
            }

            self.ensure_session(&sps)?;
            let geom = FrameGeometry::from_hevc_sps(&sps);
            let poc = self.dpb.compute_poc(&sps, first_sh);
            let (drained_prior, ref_state) = self.dpb.prepare_picture(&sps, first_sh, poc);
            for old_pic in drained_prior {
                self.readback_and_enqueue(geom, old_pic)?;
            }

            let slot = self.allocate_surface_slot()?;
            let (target_surface, ctx_id, surfaces_snapshot) = {
                let sess = self.session.as_ref().expect("session initialized");
                (sess.surfaces[slot], sess.context_id, sess.surfaces.clone())
            };

            let all_intra = pic.slices.iter().all(|(s, _)| s.slice_type == HEVC_SLICE_I);
            let no_bipred = pic.slices.iter().all(|(s, _)| s.slice_type != HEVC_SLICE_B);
            let pic_param = build_hevc_pic_param(
                &sps,
                &pps,
                first_sh,
                &ref_state,
                &surfaces_snapshot,
                target_surface,
                poc,
                all_intra,
                no_bipred,
            )?;

            let iq_matrix = sps
                .scaling_list_enabled_flag
                .then(|| build_hevc_iq_matrix(pps.effective_scaling_lists(&sps)));

            let mut bufs: Vec<VaBufferId> = Vec::with_capacity(2 + pic.slices.len() * 2);
            let create_buf = |buf_type: c_int,
                              size: usize,
                              data: *const c_void|
             -> Result<VaBufferId, CodecError> {
                let mut id: VaBufferId = VA_INVALID_ID;
                let size_u32 = u32::try_from(size).map_err(|_| {
                    CodecError::InvalidBitstream("VA buffer size overflows u32".into())
                })?;
                // SAFETY: `self.display.dpy` and `ctx_id` are valid; `data` points to `size` readable bytes.
                let rc = unsafe {
                    (self.fns.create_buffer)(
                        self.display.dpy,
                        ctx_id,
                        buf_type,
                        size_u32,
                        1,
                        data.cast_mut(),
                        &mut id,
                    )
                };
                if rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaCreateBuffer", rc));
                }
                Ok(id)
            };

            let submit_result: Result<(), CodecError> = (|| {
                bufs.push(create_buf(
                    VA_BUFFER_TYPE_PICTURE_PARAM,
                    size_of::<VaPictureParameterBufferHevc>(),
                    (&raw const pic_param).cast(),
                )?);
                if let Some(iq) = &iq_matrix {
                    bufs.push(create_buf(
                        VA_BUFFER_TYPE_IQ_MATRIX,
                        size_of::<VaIqMatrixBufferHevc>(),
                        (&raw const *iq).cast(),
                    )?);
                }

                let last_idx = pic.slices.len() - 1;
                for (slice_idx, (sh, raw_nal)) in pic.slices.iter().enumerate() {
                    let ref_pic_list = ref_state.build_ref_lists(sh);
                    let slice_param = build_hevc_slice_param(
                        sh,
                        raw_nal.len(),
                        ref_pic_list,
                        slice_idx == last_idx,
                    )?;
                    bufs.push(create_buf(
                        VA_BUFFER_TYPE_SLICE_PARAM,
                        size_of::<VaSliceParameterBufferHevc>(),
                        (&raw const slice_param).cast(),
                    )?);
                    bufs.push(create_buf(
                        VA_BUFFER_TYPE_SLICE_DATA,
                        raw_nal.len(),
                        raw_nal.as_ptr().cast(),
                    )?);
                }

                // SAFETY: Valid initialized display, context, and target surface.
                let rc =
                    unsafe { (self.fns.begin_picture)(self.display.dpy, ctx_id, target_surface) };
                if rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaBeginPicture", rc));
                }
                // SAFETY: `bufs` contains valid VA buffer IDs created for `ctx_id`.
                let render_rc = unsafe {
                    (self.fns.render_picture)(
                        self.display.dpy,
                        ctx_id,
                        bufs.as_mut_ptr(),
                        bufs.len() as c_int,
                    )
                };
                // Always close the picture bracket with `vaEndPicture`.
                // SAFETY: Matches `vaBeginPicture` above.
                let end_rc = unsafe { (self.fns.end_picture)(self.display.dpy, ctx_id) };
                if render_rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaRenderPicture", render_rc));
                }
                if end_rc != VA_STATUS_SUCCESS {
                    return Err(va_err(self.fns, "vaEndPicture", end_rc));
                }
                Ok(())
            })();

            for id in bufs {
                if id != VA_INVALID_ID {
                    // SAFETY: Destroy buffers created in this submission after `vaEndPicture`.
                    unsafe {
                        let _ = (self.fns.destroy_buffer)(self.display.dpy, id);
                    }
                }
            }
            submit_result?;

            let dpb_pic = HevcDpbPic {
                surface_slot: slot,
                poc,
                pts: pic.pts,
                is_reference: true,
                is_long_term: false,
                needs_output: first_sh.pic_output_flag,
                rps_role: HevcRpsRole::Unused,
            };

            let ready_pics = self.dpb.commit_picture(&sps, dpb_pic);
            for out_pic in ready_pics {
                self.readback_and_enqueue(geom, out_pic)?;
            }
            Ok(())
        }

        fn readback_and_enqueue(
            &mut self,
            geom: FrameGeometry,
            pic: HevcDpbPic,
        ) -> Result<(), CodecError> {
            if self.frames_produced >= self.limits.max_frames {
                return Err(CodecError::LimitsExceeded(format!(
                    "decoded frame count exceeds DecodeLimits::max_frames ({})",
                    self.limits.max_frames
                )));
            }

            let sess = self
                .session
                .as_mut()
                .ok_or_else(|| CodecError::BackendFailed {
                    backend: CodecBackendId::VaApi,
                    detail: "VA-API HEVC session missing during surface readback".into(),
                })?;
            let surface_id = sess.surfaces[pic.surface_slot];

            // SAFETY: `self.display.dpy` and `surface_id` are valid.
            let rc = unsafe { (self.fns.sync_surface)(self.display.dpy, surface_id) };
            if rc != VA_STATUS_SUCCESS {
                return Err(va_err(self.fns, "vaSyncSurface", rc));
            }

            let mut frame = self.frame_pool.pop().unwrap_or(VideoFrame {
                width: 0,
                height: 0,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
                pts: 0,
            });
            sess.copy_surface_to_frame(
                self.fns,
                self.display.dpy,
                surface_id,
                geom,
                pic.pts,
                &mut frame,
            )?;
            self.ready_frames.push_back(frame);
            self.frames_produced += 1;
            Ok(())
        }
    }

    impl VideoDecoder for VaApiHevcDecoder {
        fn backend(&self) -> CodecBackendId {
            CodecBackendId::VaApi
        }

        fn push_packet(&mut self, pkt: &EncodedPacket<'_>) -> Result<(), CodecError> {
            if pkt.data.is_empty() {
                return Ok(());
            }
            let nals = self.extradata.split_packet(pkt.data)?;
            for nal in nals {
                if nal.is_empty() {
                    continue;
                }
                let hdr = HevcNalHeader::parse(nal)?;
                match hdr.nal_unit_type {
                    NAL_VPS => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let vps = HevcVps::parse(nal)?;
                        let id = usize::from(vps.vps_id);
                        self.vps_table[id] = Some(vps);
                    }
                    NAL_SPS => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let sps = HevcSps::parse(nal)?;
                        sps.check_vaapi_main_8bit()?;
                        self.limits
                            .check_dimensions(sps.display_width, sps.display_height, 4)
                            .map_err(CodecError::LimitsExceeded)?;
                        self.limits
                            .check_dimensions(sps.coded_width(), sps.coded_height(), 4)
                            .map_err(CodecError::LimitsExceeded)?;
                        let id = usize::from(sps.sps_id);
                        self.sps_table[id] = Some(sps);
                    }
                    NAL_PPS => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let pps = HevcPps::parse(nal)?;
                        pps.check_vaapi_main_8bit()?;
                        let id = usize::from(pps.pps_id);
                        self.pps_table[id] = Some(pps);
                    }
                    NAL_EOS_NUT | NAL_EOB_NUT => {
                        if self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        self.dpb.mark_eos();
                    }
                    0..=31 => {
                        let prev_independent = self.pending_pic.as_ref().and_then(|p| {
                            p.slices
                                .iter()
                                .rev()
                                .map(|(s, _)| s)
                                .find(|s| !s.dependent_slice_segment_flag)
                        });
                        let sh = HevcSliceHeader::parse(
                            nal,
                            &self.sps_table,
                            &self.pps_table,
                            prev_independent,
                        )?;
                        if sh.first_slice_segment_in_pic_flag && self.pending_pic.is_some() {
                            self.decode_pending_picture()?;
                        }
                        let pending = self.pending_pic.get_or_insert_with(|| PendingHevcPicture {
                            pts: pkt.pts,
                            slices: Vec::new(),
                        });
                        pending.slices.push((sh, nal.to_vec()));
                    }
                    // AUD, SEI, EOS, EOB, filler, etc.
                    _ => {}
                }
            }

            self.decode_pending_picture()?;
            Ok(())
        }

        fn pull_frame_into(&mut self, out: &mut VideoFrame) -> Result<bool, CodecError> {
            let Some(frame) = self.ready_frames.pop_front() else {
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
            self.frame_pool.push(frame);
            Ok(true)
        }

        fn flush(&mut self) -> Result<(), CodecError> {
            let mut res = self.decode_pending_picture();
            let remaining = self.dpb.drain_all_output();
            if res.is_ok()
                && !remaining.is_empty()
                && let Some(geom) = self.session.as_ref().map(|s| s.geom)
            {
                for pic in remaining {
                    if let Err(err) = self.readback_and_enqueue(geom, pic) {
                        res = Err(err);
                        break;
                    }
                }
            }
            self.dpb.reset();
            res
        }
    }

    // ---------------------------------------------------------------------------------------
    // VA-API parameter builders & NV12/I420/YV12 readback helpers
    // ---------------------------------------------------------------------------------------

    fn va_err(fns: &VaApiFns, call: &str, status: VaStatus) -> CodecError {
        CodecError::BackendFailed {
            backend: CodecBackendId::VaApi,
            detail: format!("{call} failed: {}", fns.status_text(status)),
        }
    }

    fn dpb_pic_to_va(pic: &DpbPic, surfaces: &[VaSurfaceId]) -> VaPictureH264 {
        let mut flags = 0_u32;
        if pic.is_reference {
            flags |= if pic.is_long_term {
                VA_PICTURE_H264_LONG_TERM_REFERENCE
            } else {
                VA_PICTURE_H264_SHORT_TERM_REFERENCE
            };
        }
        VaPictureH264 {
            picture_id: surfaces
                .get(pic.surface_slot)
                .copied()
                .unwrap_or(VA_INVALID_SURFACE),
            frame_idx: pic.va_frame_idx(),
            flags,
            top_field_order_cnt: pic.top_poc,
            bottom_field_order_cnt: pic.bottom_poc,
            va_reserved: [0; 4],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_pic_param(
        sps: &Sps,
        pps: &Pps,
        sh: &SliceHeader,
        dpb: &H264Dpb,
        surfaces: &[VaSurfaceId],
        curr_surface: VaSurfaceId,
        top_poc: i32,
        bottom_poc: i32,
    ) -> Result<VaPictureParameterBufferH264, CodecError> {
        let mut ref_frames = [VaPictureH264::invalid(); 16];
        for (slot, pic) in ref_frames.iter_mut().zip(dpb.reference_entries()) {
            *slot = dpb_pic_to_va(pic, surfaces);
        }

        // Pack `seq_fields` matching `va/va.h` little-endian C bitfield layout.
        let min_luma_bipred_8x8 = u32::from(sps.level_idc >= 31);
        let seq_fields: u32 = (u32::from(sps.chroma_format_idc) & 0x03)
            | (u32::from(sps.separate_colour_plane_flag) << 2)
            | (u32::from(sps.gaps_in_frame_num_value_allowed_flag) << 3)
            | (u32::from(sps.frame_mbs_only_flag) << 4)
            | (u32::from(sps.mb_adaptive_frame_field_flag) << 5)
            | (u32::from(sps.direct_8x8_inference_flag) << 6)
            | (min_luma_bipred_8x8 << 7)
            | ((u32::from(sps.log2_max_frame_num_minus4) & 0x0F) << 8)
            | ((u32::from(sps.pic_order_cnt_type) & 0x03) << 12)
            | ((u32::from(sps.log2_max_pic_order_cnt_lsb_minus4) & 0x0F) << 14)
            | (u32::from(sps.delta_pic_order_always_zero_flag) << 18);

        // Pack `pic_fields` matching `va/va.h` little-endian C bitfield layout.
        let pic_fields: u32 = u32::from(pps.entropy_coding_mode_flag)
            | (u32::from(pps.weighted_pred_flag) << 1)
            | ((u32::from(pps.weighted_bipred_idc) & 0x03) << 2)
            | (u32::from(pps.transform_8x8_mode_flag) << 4)
            | (u32::from(sh.field_pic_flag) << 5)
            | (u32::from(pps.constrained_intra_pred_flag) << 6)
            | (u32::from(pps.bottom_field_pic_order_in_frame_present_flag) << 7)
            | (u32::from(pps.deblocking_filter_control_present_flag) << 8)
            | (u32::from(pps.redundant_pic_cnt_present_flag) << 9)
            | (u32::from(sh.nal_ref_idc != 0) << 10);

        Ok(VaPictureParameterBufferH264 {
            curr_pic: VaPictureH264 {
                picture_id: curr_surface,
                frame_idx: u32::from(sh.frame_num),
                flags: 0,
                top_field_order_cnt: top_poc,
                bottom_field_order_cnt: bottom_poc,
                va_reserved: [0; 4],
            },
            reference_frames: ref_frames,
            picture_width_in_mbs_minus1: sps.pic_width_in_mbs_minus1,
            picture_height_in_mbs_minus1: sps.picture_height_in_mbs_minus1()?,
            bit_depth_luma_minus8: sps.bit_depth_luma_minus8,
            bit_depth_chroma_minus8: sps.bit_depth_chroma_minus8,
            num_ref_frames: sps.max_num_ref_frames,
            seq_fields,
            num_slice_groups_minus1: 0,
            slice_group_map_type: 0,
            slice_group_change_rate_minus1: 0,
            pic_init_qp_minus26: pps.pic_init_qp_minus26,
            pic_init_qs_minus26: pps.pic_init_qs_minus26,
            chroma_qp_index_offset: pps.chroma_qp_index_offset,
            second_chroma_qp_index_offset: pps.second_chroma_qp_index_offset,
            pic_fields,
            frame_num: sh.frame_num,
            va_reserved: [0; 8],
        })
    }

    fn build_iq_matrix(m: &ScalingMatrices) -> VaIqMatrixBufferH264 {
        VaIqMatrixBufferH264 {
            scaling_list_4x4: m.list_4x4,
            scaling_list_8x8: m.list_8x8,
            va_reserved: [0; 4],
        }
    }

    fn build_slice_param(
        sh: &SliceHeader,
        nal_len: usize,
        list0: &[DpbPic],
        list1: &[DpbPic],
        surfaces: &[VaSurfaceId],
    ) -> Result<VaSliceParameterBufferH264, CodecError> {
        let slice_data_size = u32::try_from(nal_len)
            .map_err(|_| CodecError::InvalidBitstream("slice NAL exceeds u32 length".into()))?;
        let mut ref_pic_list0 = [VaPictureH264::invalid(); MAX_REF_LIST_LEN];
        for (dst, src) in ref_pic_list0.iter_mut().zip(list0.iter()) {
            *dst = dpb_pic_to_va(src, surfaces);
        }
        let mut ref_pic_list1 = [VaPictureH264::invalid(); MAX_REF_LIST_LEN];
        if sh.slice_type == SLICE_TYPE_B {
            for (dst, src) in ref_pic_list1.iter_mut().zip(list1.iter()) {
                *dst = dpb_pic_to_va(src, surfaces);
            }
        }
        let pw = &sh.pred_weight;
        Ok(VaSliceParameterBufferH264 {
            slice_data_size,
            slice_data_offset: 0,
            slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
            slice_data_bit_offset: sh.slice_data_bit_offset,
            first_mb_in_slice: sh.first_mb_in_slice,
            slice_type: sh.slice_type,
            direct_spatial_mv_pred_flag: u8::from(sh.direct_spatial_mv_pred_flag),
            num_ref_idx_l0_active_minus1: sh.num_ref_idx_l0_active_minus1,
            num_ref_idx_l1_active_minus1: sh.num_ref_idx_l1_active_minus1,
            cabac_init_idc: sh.cabac_init_idc,
            slice_qp_delta: sh.slice_qp_delta,
            disable_deblocking_filter_idc: sh.disable_deblocking_filter_idc,
            slice_alpha_c0_offset_div2: sh.slice_alpha_c0_offset_div2,
            slice_beta_offset_div2: sh.slice_beta_offset_div2,
            ref_pic_list0,
            ref_pic_list1,
            luma_log2_weight_denom: pw.luma_log2_weight_denom,
            chroma_log2_weight_denom: pw.chroma_log2_weight_denom,
            luma_weight_l0_flag: pw.luma_weight_l0_flag,
            luma_weight_l0: pw.luma_weight_l0,
            luma_offset_l0: pw.luma_offset_l0,
            chroma_weight_l0_flag: pw.chroma_weight_l0_flag,
            chroma_weight_l0: pw.chroma_weight_l0,
            chroma_offset_l0: pw.chroma_offset_l0,
            luma_weight_l1_flag: pw.luma_weight_l1_flag,
            luma_weight_l1: pw.luma_weight_l1,
            luma_offset_l1: pw.luma_offset_l1,
            chroma_weight_l1_flag: pw.chroma_weight_l1_flag,
            chroma_weight_l1: pw.chroma_weight_l1,
            chroma_offset_l1: pw.chroma_offset_l1,
            va_reserved: [0; 4],
        })
    }

    fn hevc_dpb_pic_to_va(pic: &HevcDpbPic, surfaces: &[VaSurfaceId]) -> VaPictureHevc {
        let mut flags = 0_u32;
        if pic.is_long_term {
            flags |= VA_PICTURE_HEVC_LONG_TERM_REFERENCE;
        }
        match pic.rps_role {
            HevcRpsRole::StCurrBefore => flags |= VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE,
            HevcRpsRole::StCurrAfter => flags |= VA_PICTURE_HEVC_RPS_ST_CURR_AFTER,
            HevcRpsRole::LtCurr => flags |= VA_PICTURE_HEVC_RPS_LT_CURR,
            HevcRpsRole::Unused => {}
        }
        VaPictureHevc {
            picture_id: surfaces
                .get(pic.surface_slot)
                .copied()
                .unwrap_or(VA_INVALID_SURFACE),
            pic_order_cnt: pic.poc,
            flags,
            va_reserved: [0; 4],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_hevc_pic_param(
        sps: &HevcSps,
        pps: &HevcPps,
        sh: &HevcSliceHeader,
        ref_state: &HevcRefState,
        surfaces: &[VaSurfaceId],
        curr_surface: VaSurfaceId,
        curr_poc: i32,
        all_intra: bool,
        no_bipred: bool,
    ) -> Result<VaPictureParameterBufferHevc, CodecError> {
        let mut reference_frames = [VaPictureHevc::invalid(); MAX_HEVC_REF_FRAMES];
        for (dst, src) in reference_frames.iter_mut().zip(ref_state.ref_frames.iter()) {
            *dst = hevc_dpb_pic_to_va(src, surfaces);
        }

        let (column_width_minus1, row_height_minus1) = pps.resolved_tile_dims(sps)?;

        // Pack `pic_fields` matching `va/va_dec_hevc.h` little-endian C bitfield layout.
        let pic_fields: u32 = (u32::from(sps.chroma_format_idc) & 0x03)
            | (u32::from(sps.separate_colour_plane_flag) << 2)
            | (u32::from(sps.pcm_enabled_flag) << 3)
            | (u32::from(sps.scaling_list_enabled_flag) << 4)
            | (u32::from(pps.transform_skip_enabled_flag) << 5)
            | (u32::from(sps.amp_enabled_flag) << 6)
            | (u32::from(sps.strong_intra_smoothing_enabled_flag) << 7)
            | (u32::from(pps.sign_data_hiding_enabled_flag) << 8)
            | (u32::from(pps.constrained_intra_pred_flag) << 9)
            | (u32::from(pps.cu_qp_delta_enabled_flag) << 10)
            | (u32::from(pps.weighted_pred_flag) << 11)
            | (u32::from(pps.weighted_bipred_flag) << 12)
            | (u32::from(pps.transquant_bypass_enabled_flag) << 13)
            | (u32::from(pps.tiles_enabled_flag) << 14)
            | (u32::from(pps.entropy_coding_sync_enabled_flag) << 15)
            | (u32::from(pps.pps_loop_filter_across_slices_enabled_flag) << 16)
            | (u32::from(pps.loop_filter_across_tiles_enabled_flag) << 17)
            | (u32::from(sps.pcm_loop_filter_disabled_flag) << 18)
            | (u32::from(sps.reorder_depth() == 0) << 19)
            | (u32::from(no_bipred) << 20);

        // Pack `slice_parsing_fields` matching `va/va_dec_hevc.h` little-endian C bitfield layout.
        let slice_parsing_fields: u32 = u32::from(pps.lists_modification_present_flag)
            | (u32::from(sps.long_term_ref_pics_present_flag) << 1)
            | (u32::from(sps.sps_temporal_mvp_enabled_flag) << 2)
            | (u32::from(pps.cabac_init_present_flag) << 3)
            | (u32::from(pps.output_flag_present_flag) << 4)
            | (u32::from(pps.dependent_slice_segments_enabled_flag) << 5)
            | (u32::from(pps.pps_slice_chroma_qp_offsets_present_flag) << 6)
            | (u32::from(sps.sample_adaptive_offset_enabled_flag) << 7)
            | (u32::from(pps.deblocking_filter_override_enabled_flag) << 8)
            | (u32::from(pps.pps_deblocking_filter_disabled_flag) << 9)
            | (u32::from(pps.slice_segment_header_extension_present_flag) << 10)
            | (u32::from(sh.nal_header.is_irap()) << 11)
            | (u32::from(sh.nal_header.is_idr()) << 12)
            | (u32::from(all_intra) << 13);

        let sub_layer = usize::from(sps.max_sub_layers_minus1);
        Ok(VaPictureParameterBufferHevc {
            curr_pic: VaPictureHevc {
                picture_id: curr_surface,
                pic_order_cnt: curr_poc,
                flags: 0,
                va_reserved: [0; 4],
            },
            reference_frames,
            pic_width_in_luma_samples: sps.pic_width_in_luma_samples,
            pic_height_in_luma_samples: sps.pic_height_in_luma_samples,
            pic_fields,
            sps_max_dec_pic_buffering_minus1: sps.max_dec_pic_buffering_minus1[sub_layer],
            bit_depth_luma_minus8: sps.bit_depth_luma_minus8,
            bit_depth_chroma_minus8: sps.bit_depth_chroma_minus8,
            pcm_sample_bit_depth_luma_minus1: sps.pcm_sample_bit_depth_luma_minus1,
            pcm_sample_bit_depth_chroma_minus1: sps.pcm_sample_bit_depth_chroma_minus1,
            log2_min_luma_coding_block_size_minus3: sps.log2_min_luma_coding_block_size_minus3,
            log2_diff_max_min_luma_coding_block_size: sps.log2_diff_max_min_luma_coding_block_size,
            log2_min_transform_block_size_minus2: sps.log2_min_luma_transform_block_size_minus2,
            log2_diff_max_min_transform_block_size: sps.log2_diff_max_min_luma_transform_block_size,
            log2_min_pcm_luma_coding_block_size_minus3: sps
                .log2_min_pcm_luma_coding_block_size_minus3,
            log2_diff_max_min_pcm_luma_coding_block_size: sps
                .log2_diff_max_min_pcm_luma_coding_block_size,
            max_transform_hierarchy_depth_intra: sps.max_transform_hierarchy_depth_intra,
            max_transform_hierarchy_depth_inter: sps.max_transform_hierarchy_depth_inter,
            init_qp_minus26: pps.init_qp_minus26,
            diff_cu_qp_delta_depth: pps.diff_cu_qp_delta_depth,
            pps_cb_qp_offset: pps.pps_cb_qp_offset,
            pps_cr_qp_offset: pps.pps_cr_qp_offset,
            log2_parallel_merge_level_minus2: pps.log2_parallel_merge_level_minus2,
            num_tile_columns_minus1: pps.num_tile_columns_minus1,
            num_tile_rows_minus1: pps.num_tile_rows_minus1,
            column_width_minus1,
            row_height_minus1,
            slice_parsing_fields,
            log2_max_pic_order_cnt_lsb_minus4: sps.log2_max_pic_order_cnt_lsb_minus4,
            num_short_term_ref_pic_sets: sps.st_rps.len() as u8,
            num_long_term_ref_pic_sps: sps.lt_ref_pic_poc_lsb_sps.len() as u8,
            num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
            pps_beta_offset_div2: pps.pps_beta_offset_div2,
            pps_tc_offset_div2: pps.pps_tc_offset_div2,
            num_extra_slice_header_bits: pps.num_extra_slice_header_bits,
            st_rps_bits: sh.st_rps_bits,
            va_reserved: [0; 8],
        })
    }

    fn build_hevc_iq_matrix(m: &HevcScalingLists) -> VaIqMatrixBufferHevc {
        VaIqMatrixBufferHevc {
            scaling_list_4x4: m.list_4x4,
            scaling_list_8x8: m.list_8x8,
            scaling_list_16x16: m.list_16x16,
            scaling_list_32x32: m.list_32x32,
            scaling_list_dc_16x16: m.dc_16x16,
            scaling_list_dc_32x32: m.dc_32x32,
            va_reserved: [0; 4],
        }
    }

    fn build_hevc_slice_param(
        sh: &HevcSliceHeader,
        nal_len: usize,
        ref_pic_list: [[u8; MAX_HEVC_REF_FRAMES]; 2],
        last_slice_of_pic: bool,
    ) -> Result<VaSliceParameterBufferHevc, CodecError> {
        let slice_data_size = u32::try_from(nal_len).map_err(|_| {
            CodecError::InvalidBitstream("HEVC slice NAL exceeds u32 length".into())
        })?;

        // Pack `LongSliceFlags` matching `va/va_dec_hevc.h` little-endian C bitfield layout.
        let long_slice_flags: u32 = u32::from(last_slice_of_pic)
            | (u32::from(sh.dependent_slice_segment_flag) << 1)
            | ((u32::from(sh.slice_type) & 0x03) << 2)
            | ((u32::from(sh.colour_plane_id) & 0x03) << 4)
            | (u32::from(sh.slice_sao_luma_flag) << 6)
            | (u32::from(sh.slice_sao_chroma_flag) << 7)
            | (u32::from(sh.mvd_l1_zero_flag) << 8)
            | (u32::from(sh.cabac_init_flag) << 9)
            | (u32::from(sh.slice_temporal_mvp_enabled_flag) << 10)
            | (u32::from(sh.slice_deblocking_filter_disabled_flag) << 11)
            | (u32::from(sh.collocated_from_l0_flag) << 12)
            | (u32::from(sh.slice_loop_filter_across_slices_enabled_flag) << 13);

        let pw = &sh.pred_weight;
        // Per `va/va_dec_hevc.h` (and FFmpeg's VA-API HEVC convention), the slice data buffer
        // contains the whole NAL unit (`slice_data_offset = 0`, `slice_data_size = nal_len`).
        // `slice_data_byte_offset` counts RBSP bytes from the start of the NAL (including the
        // 2-byte NAL header) after `0x00 0x00 0x03` emulation-prevention bytes are removed, with
        // the removed emulation-prevention byte count reported separately in
        // `slice_data_num_emu_prevn_bytes`.
        Ok(VaSliceParameterBufferHevc {
            slice_data_size,
            slice_data_offset: 0,
            slice_data_flag: VA_SLICE_DATA_FLAG_ALL,
            slice_data_byte_offset: sh.slice_data_byte_offset,
            slice_segment_address: sh.slice_segment_address,
            ref_pic_list,
            long_slice_flags,
            collocated_ref_idx: sh.collocated_ref_idx,
            num_ref_idx_l0_active_minus1: sh.num_ref_idx_l0_active_minus1,
            num_ref_idx_l1_active_minus1: sh.num_ref_idx_l1_active_minus1,
            slice_qp_delta: sh.slice_qp_delta,
            slice_cb_qp_offset: sh.slice_cb_qp_offset,
            slice_cr_qp_offset: sh.slice_cr_qp_offset,
            slice_beta_offset_div2: sh.slice_beta_offset_div2,
            slice_tc_offset_div2: sh.slice_tc_offset_div2,
            luma_log2_weight_denom: pw.luma_log2_weight_denom,
            delta_chroma_log2_weight_denom: pw.delta_chroma_log2_weight_denom,
            delta_luma_weight_l0: pw.delta_luma_weight_l0,
            luma_offset_l0: pw.luma_offset_l0,
            delta_chroma_weight_l0: pw.delta_chroma_weight_l0,
            chroma_offset_l0: pw.chroma_offset_l0,
            delta_luma_weight_l1: pw.delta_luma_weight_l1,
            luma_offset_l1: pw.luma_offset_l1,
            delta_chroma_weight_l1: pw.delta_chroma_weight_l1,
            chroma_offset_l1: pw.chroma_offset_l1,
            five_minus_max_num_merge_cand: sh.five_minus_max_num_merge_cand,
            num_entry_point_offsets: sh.num_entry_point_offsets,
            entry_offset_to_subset_array: sh.entry_offset_to_subset_array,
            slice_data_num_emu_prevn_bytes: sh.slice_data_num_emu_prevn_bytes,
            va_reserved: [0; 2],
        })
    }

    fn map_and_copy_va_image(
        fns: &VaApiFns,
        dpy: VaDisplay,
        image: &VaImage,
        geom: FrameGeometry,
        pts: i64,
        out: &mut VideoFrame,
    ) -> Result<(), CodecError> {
        let mut ptr: *mut c_void = null_mut();
        // SAFETY: `image.buf` is a valid VAImage buffer ID on `dpy`.
        let rc = unsafe { (fns.map_buffer)(dpy, image.buf, &mut ptr) };
        if rc != VA_STATUS_SUCCESS {
            return Err(va_err(fns, "vaMapBuffer", rc));
        }
        if ptr.is_null() {
            // SAFETY: Unmap buffer if null was returned unexpectedly.
            unsafe {
                let _ = (fns.unmap_buffer)(dpy, image.buf);
            }
            return Err(CodecError::BackendFailed {
                backend: CodecBackendId::VaApi,
                detail: "vaMapBuffer returned null pointer".into(),
            });
        }

        let copy_res = {
            let total_size = image.data_size as usize;
            // SAFETY: `vaMapBuffer` mapped `image.data_size` readable bytes at `ptr`.
            let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), total_size) };
            copy_va_image_bytes(bytes, image, geom, pts, out)
        };

        // SAFETY: Matches `vaMapBuffer` above.
        let unmap_rc = unsafe { (fns.unmap_buffer)(dpy, image.buf) };
        copy_res?;
        if unmap_rc != VA_STATUS_SUCCESS {
            return Err(va_err(fns, "vaUnmapBuffer", unmap_rc));
        }
        Ok(())
    }

    fn copy_va_image_bytes(
        src: &[u8],
        image: &VaImage,
        geom: FrameGeometry,
        pts: i64,
        out: &mut VideoFrame,
    ) -> Result<(), CodecError> {
        let w = geom.display_width as usize;
        let h = geom.display_height as usize;
        let crop_x = geom.crop_left as usize;
        let crop_y = geom.crop_top as usize;
        let (cw_u32, ch_u32) =
            VideoFrame::chroma_dimensions(geom.display_width, geom.display_height);
        let cw = cw_u32 as usize;
        let ch = ch_u32 as usize;
        let crop_cx = crop_x / 2;
        let crop_cy = crop_y / 2;

        out.width = geom.display_width;
        out.height = geom.display_height;
        out.pts = pts;
        out.y.clear();
        out.y.reserve(w * h);
        out.u.clear();
        out.u.reserve(cw * ch);
        out.v.clear();
        out.v.reserve(cw * ch);

        let y_off = image.offsets[0] as usize;
        let y_pitch = image.pitches[0] as usize;
        for row in 0..h {
            let row_start = y_off
                .checked_add(
                    (crop_y + row)
                        .checked_mul(y_pitch)
                        .ok_or_else(overflow_err)?,
                )
                .and_then(|v| v.checked_add(crop_x))
                .ok_or_else(overflow_err)?;
            let row_end = row_start.checked_add(w).ok_or_else(overflow_err)?;
            let line = src.get(row_start..row_end).ok_or_else(oob_err)?;
            out.y.extend_from_slice(line);
        }

        match image.format.fourcc {
            VA_FOURCC_NV12 => {
                let uv_off = image.offsets[1] as usize;
                let uv_pitch = image.pitches[1] as usize;
                for row in 0..ch {
                    let row_start = uv_off
                        .checked_add(
                            (crop_cy + row)
                                .checked_mul(uv_pitch)
                                .ok_or_else(overflow_err)?,
                        )
                        .and_then(|v| v.checked_add(crop_cx * 2))
                        .ok_or_else(overflow_err)?;
                    let row_end = row_start.checked_add(cw * 2).ok_or_else(overflow_err)?;
                    let line = src.get(row_start..row_end).ok_or_else(oob_err)?;
                    for pair in line.as_chunks::<2>().0 {
                        out.u.push(pair[0]);
                        out.v.push(pair[1]);
                    }
                }
            }
            VA_FOURCC_I420 | VA_FOURCC_YV12 => {
                let (u_idx, v_idx) = if image.format.fourcc == VA_FOURCC_I420 {
                    (1, 2)
                } else {
                    (2, 1)
                };
                let u_off = image.offsets[u_idx] as usize;
                let u_pitch = image.pitches[u_idx] as usize;
                let v_off = image.offsets[v_idx] as usize;
                let v_pitch = image.pitches[v_idx] as usize;
                for row in 0..ch {
                    let us = u_off
                        .checked_add(
                            (crop_cy + row)
                                .checked_mul(u_pitch)
                                .ok_or_else(overflow_err)?,
                        )
                        .and_then(|v| v.checked_add(crop_cx))
                        .ok_or_else(overflow_err)?;
                    let ue = us.checked_add(cw).ok_or_else(overflow_err)?;
                    let vs = v_off
                        .checked_add(
                            (crop_cy + row)
                                .checked_mul(v_pitch)
                                .ok_or_else(overflow_err)?,
                        )
                        .and_then(|v| v.checked_add(crop_cx))
                        .ok_or_else(overflow_err)?;
                    let ve = vs.checked_add(cw).ok_or_else(overflow_err)?;
                    out.u
                        .extend_from_slice(src.get(us..ue).ok_or_else(oob_err)?);
                    out.v
                        .extend_from_slice(src.get(vs..ve).ok_or_else(oob_err)?);
                }
            }
            other => {
                return Err(CodecError::UnsupportedProfile(format!(
                    "unsupported VAImage fourcc 0x{other:08x}"
                )));
            }
        }
        Ok(())
    }

    fn overflow_err() -> CodecError {
        CodecError::BackendFailed {
            backend: CodecBackendId::VaApi,
            detail: "VAImage plane offset arithmetic overflow".into(),
        }
    }

    fn oob_err() -> CodecError {
        CodecError::BackendFailed {
            backend: CodecBackendId::VaApi,
            detail: "VAImage plane extends past mapped buffer data_size".into(),
        }
    }
}
