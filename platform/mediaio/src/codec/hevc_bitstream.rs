//! Bounded pure-Rust HEVC (ITU-T H.265) Annex B / `hvcC` bitstream, VPS, SPS, PPS, slice
//! segment header, scaling list, short-term/long-term RPS, and DPB parser for the Linux VA-API
//! HEVC hardware decoder backend (CODEC-design.md §2.4, §3.3).
//!
//! `libva` does not include a bitstream or reference-picture parser, and Broadsword must never
//! load GPL distro `libavcodec.so`. This module parses HEVC NAL units, parameter sets, slice
//! headers, scaling matrices, POC values, RPS sets, reference picture lists, and DPB state using
//! bounded, overflow-checked arithmetic so malformed or adversarial inputs return
//! [`CodecError::InvalidBitstream`] or [`CodecError::UnsupportedProfile`] with zero panics.

use super::bitstream::{
    RbspReader, split_annexb_nals, split_length_prefixed_nals, strip_epb_bounded,
    walks_length_prefixed,
};
use crate::codec::types::CodecError;

/// Maximum bytes of an HEVC parameter set (VPS/SPS/PPS) NAL inspected for RBSP decoding.
const MAX_PARAM_SET_RBSP_BYTES: usize = 4096;

/// Maximum bytes of an HEVC slice NAL inspected when stripping emulation prevention bytes for the
/// slice segment header (covers weighted prediction, RPS, and tile/WPP entry-point offsets).
const MAX_SLICE_HEADER_RBSP_BYTES: usize = 4096;

/// Maximum number of NAL units accepted from an `hvcC` configuration record.
const MAX_HVCC_PARAM_NALS: usize = 256;

/// Maximum number of HEVC DPB slots (ITU-T H.265 Table A.1 ceiling is 16 total pictures;
/// VA-API `VAPictureParameterBufferHEVC::ReferenceFrames` holds up to 15 reference pictures).
pub(crate) const MAX_HEVC_DPB_FRAMES: usize = 16;

/// Maximum number of reference frame entries in `VAPictureParameterBufferHEVC::ReferenceFrames`
/// and `VASliceParameterBufferHEVC::RefPicList[2][15]`.
pub(crate) const MAX_HEVC_REF_FRAMES: usize = 15;

/// Maximum number of SPS short-term reference picture sets (`0..=64`).
const MAX_SHORT_TERM_RPS: usize = 64;

/// Maximum number of SPS long-term reference pictures (`0..=32`).
const MAX_LONG_TERM_SPS: usize = 32;

/// Maximum number of tile columns supported by VA-API (`column_width_minus1[19]`).
pub(crate) const MAX_TILE_COLUMNS: usize = 19;

/// Maximum number of tile rows supported by VA-API (`row_height_minus1[21]`).
pub(crate) const MAX_TILE_ROWS: usize = 21;

/// Maximum entry-point offsets parsed in a single slice header before rejecting as oversized.
const MAX_ENTRY_POINT_OFFSETS: u32 = 4096;

/// Maximum slice segment header extension bytes skipped.
const MAX_SLICE_EXT_BYTES: u32 = 256;

// HEVC NAL unit types (ITU-T H.265 Table 7-1).
pub(crate) const NAL_TRAIL_N: u8 = 0;
#[cfg(test)]
pub(crate) const NAL_TRAIL_R: u8 = 1;
pub(crate) const NAL_TSA_N: u8 = 2;
pub(crate) const NAL_STSA_N: u8 = 4;
pub(crate) const NAL_RADL_N: u8 = 6;
pub(crate) const NAL_RADL_R: u8 = 7;
pub(crate) const NAL_RASL_N: u8 = 8;
pub(crate) const NAL_RASL_R: u8 = 9;
pub(crate) const NAL_BLA_W_LP: u8 = 16;
#[cfg(test)]
pub(crate) const NAL_BLA_W_RADL: u8 = 17;
pub(crate) const NAL_BLA_N_LP: u8 = 18;
pub(crate) const NAL_IDR_W_RADL: u8 = 19;
pub(crate) const NAL_IDR_N_LP: u8 = 20;
pub(crate) const NAL_CRA_NUT: u8 = 21;
pub(crate) const NAL_VPS: u8 = 32;
pub(crate) const NAL_SPS: u8 = 33;
pub(crate) const NAL_PPS: u8 = 34;
pub(crate) const NAL_EOS_NUT: u8 = 36;
pub(crate) const NAL_EOB_NUT: u8 = 37;

// HEVC slice_type values (ITU-T H.265 Table 7-7).
pub(crate) const HEVC_SLICE_B: u8 = 0;
pub(crate) const HEVC_SLICE_P: u8 = 1;
pub(crate) const HEVC_SLICE_I: u8 = 2;

// ITU-T H.265 6.5.3 up-right diagonal scan order -> raster index for 4x4 blocks.
const DIAG_SCAN_4X4: [usize; 16] = [0, 4, 1, 8, 5, 2, 12, 9, 6, 3, 13, 10, 7, 14, 11, 15];

// ITU-T H.265 6.5.3 up-right diagonal scan order -> raster index for 8x8 blocks.
#[rustfmt::skip]
const DIAG_SCAN_8X8: [usize; 64] = [
     0,  8,  1, 16,  9,  2, 24, 17,
    10,  3, 32, 25, 18, 11,  4, 40,
    33, 26, 19, 12,  5, 48, 41, 34,
    27, 20, 13,  6, 56, 49, 42, 35,
    28, 21, 14,  7, 57, 50, 43, 36,
    29, 22, 15, 58, 51, 44, 37, 30,
    23, 59, 52, 45, 38, 31, 60, 53,
    46, 39, 61, 54, 47, 62, 55, 63,
];

// ITU-T H.265 Table 7-6 Default_8x8_Intra in raster scan order.
#[rustfmt::skip]
const DEFAULT_8X8_INTRA_RASTER: [u8; 64] = [
    16, 16, 16, 16, 17, 18, 21, 24,
    16, 16, 16, 16, 17, 19, 22, 25,
    16, 16, 17, 18, 20, 22, 25, 29,
    16, 16, 18, 21, 24, 27, 31, 36,
    17, 17, 20, 24, 30, 35, 41, 47,
    18, 19, 22, 27, 35, 44, 54, 65,
    21, 22, 25, 31, 41, 54, 70, 88,
    24, 25, 29, 36, 47, 65, 88, 115,
];

// ITU-T H.265 Table 7-6 Default_8x8_Inter in raster scan order.
#[rustfmt::skip]
const DEFAULT_8X8_INTER_RASTER: [u8; 64] = [
    16, 16, 16, 16, 17, 18, 20, 24,
    16, 16, 16, 17, 18, 20, 24, 25,
    16, 16, 17, 18, 20, 24, 25, 28,
    16, 17, 18, 20, 24, 25, 28, 33,
    17, 18, 20, 24, 25, 28, 33, 41,
    18, 20, 24, 25, 28, 33, 41, 54,
    20, 24, 25, 28, 33, 41, 54, 71,
    24, 25, 28, 33, 41, 54, 71, 91,
];

fn invalid(msg: impl Into<String>) -> CodecError {
    CodecError::InvalidBitstream(msg.into())
}

fn unsupported(msg: impl Into<String>) -> CodecError {
    CodecError::UnsupportedProfile(msg.into())
}

fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// Returns `ceil(log2(v))` for `v >= 1` (`0` for `v <= 1`).
fn ceil_log2(v: u32) -> u32 {
    if v <= 1 {
        0
    } else {
        32 - (v - 1).leading_zeros()
    }
}

/// Strips `0x00 0x00 0x03` emulation prevention bytes from `nal_body` up to `max_bytes` RBSP
/// bytes, returning `(rbsp, epb_after)` where `epb_after[i]` is the cumulative number of `0x03`
/// emulation prevention bytes skipped up to and including the emission of `rbsp[i]`.
fn strip_epb_with_counts(nal_body: &[u8], max_bytes: usize) -> (Vec<u8>, Vec<u16>) {
    let cap = nal_body.len().min(max_bytes);
    let mut rbsp = Vec::with_capacity(cap);
    let mut epb_after = Vec::with_capacity(cap);
    let mut zeros = 0_usize;
    let mut epb_count = 0_u16;
    for &b in nal_body {
        if rbsp.len() >= max_bytes {
            break;
        }
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            epb_count = epb_count.saturating_add(1);
            continue;
        }
        rbsp.push(b);
        epb_after.push(epb_count);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    (rbsp, epb_after)
}

// ---------------------------------------------------------------------------------------------
// HEVC NAL unit header (ITU-T H.265 7.3.1.2)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HevcNalHeader {
    pub nal_unit_type: u8,
    pub nuh_layer_id: u8,
    pub nuh_temporal_id_plus1: u8,
}

impl HevcNalHeader {
    pub(crate) fn parse(nal: &[u8]) -> Result<Self, CodecError> {
        if nal.len() < 2 {
            return Err(invalid("HEVC NAL shorter than 2-byte header"));
        }
        if nal[0] & 0x80 != 0 {
            return Err(invalid("HEVC NAL has non-zero forbidden_zero_bit"));
        }
        let nal_unit_type = (nal[0] >> 1) & 0x3F;
        let nuh_layer_id = ((nal[0] & 0x01) << 5) | ((nal[1] >> 3) & 0x1F);
        let nuh_temporal_id_plus1 = nal[1] & 0x07;
        if nuh_temporal_id_plus1 == 0 {
            return Err(invalid("HEVC NAL has zero nuh_temporal_id_plus1"));
        }
        Ok(Self {
            nal_unit_type,
            nuh_layer_id,
            nuh_temporal_id_plus1,
        })
    }

    pub(crate) const fn temporal_id(self) -> u8 {
        self.nuh_temporal_id_plus1 - 1
    }

    pub(crate) const fn is_vcl(self) -> bool {
        self.nal_unit_type <= 31
    }

    pub(crate) const fn is_idr(self) -> bool {
        matches!(self.nal_unit_type, NAL_IDR_W_RADL | NAL_IDR_N_LP)
    }

    pub(crate) const fn is_bla(self) -> bool {
        self.nal_unit_type >= NAL_BLA_W_LP && self.nal_unit_type <= NAL_BLA_N_LP
    }

    #[cfg(test)]
    pub(crate) const fn is_cra(self) -> bool {
        self.nal_unit_type == NAL_CRA_NUT
    }

    pub(crate) const fn is_irap(self) -> bool {
        self.nal_unit_type >= NAL_BLA_W_LP && self.nal_unit_type <= NAL_CRA_NUT
    }

    pub(crate) const fn is_radl(self) -> bool {
        matches!(self.nal_unit_type, NAL_RADL_N | NAL_RADL_R)
    }

    pub(crate) const fn is_rasl(self) -> bool {
        matches!(self.nal_unit_type, NAL_RASL_N | NAL_RASL_R)
    }

    #[cfg(test)]
    pub(crate) const fn is_eos_or_eob(self) -> bool {
        matches!(self.nal_unit_type, NAL_EOS_NUT | NAL_EOB_NUT)
    }

    pub(crate) const fn is_sublayer_non_ref(self) -> bool {
        matches!(
            self.nal_unit_type,
            NAL_TRAIL_N | NAL_TSA_N | NAL_STSA_N | NAL_RADL_N | NAL_RASL_N | 10 | 12 | 14
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Annex B / hvcC extradata & packet framing (ISO/IEC 14496-15 §8.3.3.1.2)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct HevcExtradata {
    /// Out-of-band raw NAL units (typically VPS, SPS, and PPS).
    pub param_nals: Vec<Vec<u8>>,
    /// `Some(1..=4)` when extradata was an ISO/IEC 14496-15 `hvcC` record.
    pub nal_length_size: Option<usize>,
}

impl HevcExtradata {
    pub(crate) fn parse(extradata: &[u8]) -> Result<Self, CodecError> {
        if extradata.is_empty() {
            return Ok(Self {
                param_nals: Vec::new(),
                nal_length_size: None,
            });
        }
        if is_annexb(extradata) {
            let nals = split_annexb_nals(extradata)?;
            return Ok(Self {
                param_nals: nals.into_iter().map(<[u8]>::to_vec).collect(),
                nal_length_size: None,
            });
        }
        // ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord` (`hvcC`): 23-byte fixed header.
        if extradata.len() < 23 || extradata[0] != 1 {
            return Err(invalid("malformed hvcC extradata record"));
        }
        let nal_length_size = usize::from(extradata[21] & 0x03) + 1;
        let num_arrays = usize::from(extradata[22]);
        let mut pos = 23_usize;
        let mut param_nals = Vec::new();
        for _ in 0..num_arrays {
            let _array_hdr = *extradata
                .get(pos)
                .ok_or_else(|| invalid("truncated hvcC NAL array header"))?;
            pos += 1;
            let count_bytes = extradata
                .get(pos..pos + 2)
                .ok_or_else(|| invalid("truncated hvcC numNalus"))?;
            let num_nalus = usize::from(u16::from_be_bytes([count_bytes[0], count_bytes[1]]));
            pos += 2;
            for _ in 0..num_nalus {
                if param_nals.len() >= MAX_HVCC_PARAM_NALS {
                    return Err(invalid("hvcC record exceeds maximum parameter NAL count"));
                }
                let len_bytes = extradata
                    .get(pos..pos + 2)
                    .ok_or_else(|| invalid("truncated hvcC nalUnitLength"))?;
                let nal_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
                pos += 2;
                if nal_len < 2 {
                    return Err(invalid("empty or undersized NAL unit in hvcC record"));
                }
                let end = pos
                    .checked_add(nal_len)
                    .ok_or_else(|| invalid("hvcC NAL length overflow"))?;
                let nal = extradata
                    .get(pos..end)
                    .ok_or_else(|| invalid("truncated hvcC NAL payload"))?;
                param_nals.push(nal.to_vec());
                pos = end;
            }
        }
        Ok(Self {
            param_nals,
            nal_length_size: Some(nal_length_size),
        })
    }

    pub(crate) fn split_packet<'a>(&self, data: &'a [u8]) -> Result<Vec<&'a [u8]>, CodecError> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(nal_len) = self.nal_length_size
            && (walks_length_prefixed(data, nal_len) || !is_annexb(data))
        {
            return split_length_prefixed_nals(data, nal_len);
        }
        if is_annexb(data) {
            return split_annexb_nals(data);
        }
        let nals = split_annexb_nals(data)?;
        if !nals.is_empty() {
            return Ok(nals);
        }
        Err(invalid(
            "HEVC packet contains neither Annex B start codes nor valid hvcC length-prefixed NALs",
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// Profile-Tier-Level (ITU-T H.265 7.3.3)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProfileTierLevel {
    pub general_profile_space: u8,
    pub general_tier_flag: bool,
    pub general_profile_idc: u8,
    pub general_profile_compatibility_flags: u32,
    pub general_level_idc: u8,
}

fn parse_profile_tier_level(
    br: &mut RbspReader<'_>,
    profile_present_flag: bool,
    max_num_sub_layers_minus1: u8,
) -> Result<ProfileTierLevel, CodecError> {
    let mut general_profile_space = 0_u8;
    let mut general_tier_flag = false;
    let mut general_profile_idc = 0_u8;
    let mut general_profile_compatibility_flags = 0_u32;

    if profile_present_flag {
        general_profile_space = br.read_bits(2)? as u8;
        general_tier_flag = br.read_flag()?;
        general_profile_idc = br.read_bits(5)? as u8;
        general_profile_compatibility_flags = br.read_bits(32)?;
        // 48 bits of general_constraint_indicator_flags (progressive, interlaced, non_packed,
        // frame_only, plus 44 reserved/extension bits).
        let _hi = br.read_bits(24)?;
        let _lo = br.read_bits(24)?;
    }
    let general_level_idc = br.read_bits(8)? as u8;

    let count = usize::from(max_num_sub_layers_minus1);
    let mut sub_profile_present = [false; 7];
    let mut sub_level_present = [false; 7];
    for i in 0..count {
        sub_profile_present[i] = br.read_flag()?;
        sub_level_present[i] = br.read_flag()?;
    }
    if count > 0 {
        for _ in count..8 {
            let _reserved_zero_2bits = br.read_bits(2)?;
        }
    }
    for i in 0..count {
        if sub_profile_present[i] {
            let _ = br.read_bits(8)?; // space + tier + profile_idc
            let _ = br.read_bits(32)?; // compatibility flags
            let _ = br.read_bits(24)?; // constraint flags hi
            let _ = br.read_bits(24)?; // constraint flags lo
        }
        if sub_level_present[i] {
            let _ = br.read_bits(8)?; // sub_layer_level_idc
        }
    }

    Ok(ProfileTierLevel {
        general_profile_space,
        general_tier_flag,
        general_profile_idc,
        general_profile_compatibility_flags,
        general_level_idc,
    })
}

// ---------------------------------------------------------------------------------------------
// Scaling lists (ITU-T H.265 7.3.4, Tables 7-5 / 7-6, raster order for VAIQMatrixBufferHEVC)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcScalingLists {
    pub list_4x4: [[u8; 16]; 6],
    pub list_8x8: [[u8; 64]; 6],
    pub list_16x16: [[u8; 64]; 6],
    pub list_32x32: [[u8; 64]; 2],
    pub dc_16x16: [u8; 6],
    pub dc_32x32: [u8; 2],
}

impl HevcScalingLists {
    /// HEVC default scaling lists (Tables 7-5 and 7-6) in raster scan order.
    pub(crate) fn default_tables() -> Self {
        let mut list_8x8 = [[16_u8; 64]; 6];
        let mut list_16x16 = [[16_u8; 64]; 6];
        for i in 0..3 {
            list_8x8[i] = DEFAULT_8X8_INTRA_RASTER;
            list_16x16[i] = DEFAULT_8X8_INTRA_RASTER;
        }
        for i in 3..6 {
            list_8x8[i] = DEFAULT_8X8_INTER_RASTER;
            list_16x16[i] = DEFAULT_8X8_INTER_RASTER;
        }
        Self {
            list_4x4: [[16_u8; 16]; 6],
            list_8x8,
            list_16x16,
            list_32x32: [DEFAULT_8X8_INTRA_RASTER, DEFAULT_8X8_INTER_RASTER],
            dc_16x16: [16_u8; 6],
            dc_32x32: [16_u8; 2],
        }
    }

    fn parse(br: &mut RbspReader<'_>) -> Result<Self, CodecError> {
        let defaults = Self::default_tables();
        let mut out = defaults.clone();

        for size_id in 0..4_usize {
            let step = if size_id == 3 { 3 } else { 1 };
            let mut matrix_id = 0_usize;
            while matrix_id < 6 {
                let pred_mode_flag = br.read_flag()?;
                let dst_idx = if size_id == 3 {
                    matrix_id / 3
                } else {
                    matrix_id
                };
                if !pred_mode_flag {
                    let delta = br.read_ue()? as usize;
                    if delta == 0 {
                        match size_id {
                            0 => out.list_4x4[dst_idx] = defaults.list_4x4[dst_idx],
                            1 => out.list_8x8[dst_idx] = defaults.list_8x8[dst_idx],
                            2 => {
                                out.list_16x16[dst_idx] = defaults.list_16x16[dst_idx];
                                out.dc_16x16[dst_idx] = defaults.dc_16x16[dst_idx];
                            }
                            3 => {
                                out.list_32x32[dst_idx] = defaults.list_32x32[dst_idx];
                                out.dc_32x32[dst_idx] = defaults.dc_32x32[dst_idx];
                            }
                            _ => unreachable!(),
                        }
                    } else {
                        let offset = delta
                            .checked_mul(step)
                            .ok_or_else(|| invalid("scaling_list_pred_matrix_id_delta overflow"))?;
                        let ref_matrix_id = matrix_id.checked_sub(offset).ok_or_else(|| {
                            invalid("scaling_list_pred_matrix_id_delta exceeds matrix_id")
                        })?;
                        let src_idx = if size_id == 3 {
                            ref_matrix_id / 3
                        } else {
                            ref_matrix_id
                        };
                        match size_id {
                            0 => out.list_4x4[dst_idx] = out.list_4x4[src_idx],
                            1 => out.list_8x8[dst_idx] = out.list_8x8[src_idx],
                            2 => {
                                out.list_16x16[dst_idx] = out.list_16x16[src_idx];
                                out.dc_16x16[dst_idx] = out.dc_16x16[src_idx];
                            }
                            3 => {
                                out.list_32x32[dst_idx] = out.list_32x32[src_idx];
                                out.dc_32x32[dst_idx] = out.dc_32x32[src_idx];
                            }
                            _ => unreachable!(),
                        }
                    }
                } else {
                    let mut next_coef = 8_i32;
                    let coef_num = if size_id == 0 { 16_usize } else { 64_usize };
                    if size_id >= 2 {
                        let dc_minus8 = br.read_se()?;
                        if !(-7..=247).contains(&dc_minus8) {
                            return Err(invalid(
                                "HEVC scaling_list_dc_coef_minus8 out of range [-7, 247]",
                            ));
                        }
                        next_coef = dc_minus8 + 8;
                        if size_id == 2 {
                            out.dc_16x16[dst_idx] = next_coef as u8;
                        } else {
                            out.dc_32x32[dst_idx] = next_coef as u8;
                        }
                    }
                    let mut diag = [0_u8; 64];
                    for slot in diag.iter_mut().take(coef_num) {
                        let delta = br.read_se()?;
                        if !(-128..=127).contains(&delta) {
                            return Err(invalid(
                                "HEVC scaling_list_delta_coef out of range [-128, 127]",
                            ));
                        }
                        next_coef = (next_coef + delta + 256) % 256;
                        if next_coef == 0 {
                            return Err(invalid(
                                "HEVC scaling list coefficient must be in 1..=255",
                            ));
                        }
                        *slot = next_coef as u8;
                    }
                    match size_id {
                        0 => {
                            let mut raster = [16_u8; 16];
                            for (i, &pos) in DIAG_SCAN_4X4.iter().enumerate() {
                                raster[pos] = diag[i];
                            }
                            out.list_4x4[dst_idx] = raster;
                        }
                        1..=3 => {
                            let mut raster = [16_u8; 64];
                            for (i, &pos) in DIAG_SCAN_8X8.iter().enumerate() {
                                raster[pos] = diag[i];
                            }
                            match size_id {
                                1 => out.list_8x8[dst_idx] = raster,
                                2 => out.list_16x16[dst_idx] = raster,
                                3 => out.list_32x32[dst_idx] = raster,
                                _ => unreachable!(),
                            }
                        }
                        _ => unreachable!(),
                    }
                }
                matrix_id += step;
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Short-Term Reference Picture Set (ITU-T H.265 7.3.7)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ShortTermRps {
    /// Negative delta POCs (each `< 0`), ordered by decreasing magnitude or as coded.
    pub delta_poc_s0: Vec<i32>,
    pub used_s0: Vec<bool>,
    /// Positive delta POCs (each `> 0`).
    pub delta_poc_s1: Vec<i32>,
    pub used_s1: Vec<bool>,
}

impl ShortTermRps {
    pub(crate) fn num_used_by_curr(&self) -> usize {
        self.used_s0.iter().filter(|&&u| u).count() + self.used_s1.iter().filter(|&&u| u).count()
    }
}

fn parse_st_ref_pic_set(
    br: &mut RbspReader<'_>,
    st_rps_idx: usize,
    num_sps_rps: usize,
    prev_sets: &[ShortTermRps],
) -> Result<ShortTermRps, CodecError> {
    let inter_pred = if st_rps_idx != 0 {
        br.read_flag()?
    } else {
        false
    };

    if inter_pred {
        let delta_idx_minus1 = if st_rps_idx == num_sps_rps {
            br.read_ue()? as usize
        } else {
            0
        };
        let delta_idx = delta_idx_minus1
            .checked_add(1)
            .ok_or_else(|| invalid("st_ref_pic_set delta_idx overflow"))?;
        if delta_idx > st_rps_idx {
            return Err(invalid("st_ref_pic_set delta_idx_minus1 exceeds stRpsIdx"));
        }
        let ref_rps_idx = st_rps_idx - delta_idx;
        let ref_rps = prev_sets
            .get(ref_rps_idx)
            .ok_or_else(|| invalid("st_ref_pic_set reference index out of bounds"))?;

        let delta_rps_sign = br.read_bit()?;
        let abs_delta_rps_minus1 = br.read_ue()?;
        if abs_delta_rps_minus1 > 32767 {
            return Err(invalid("abs_delta_rps_minus1 exceeds 32767"));
        }
        let mag = (abs_delta_rps_minus1 as i32) + 1;
        let delta_rps = if delta_rps_sign != 0 { -mag } else { mag };

        let ref_num_neg = ref_rps.delta_poc_s0.len();
        let ref_num_pos = ref_rps.delta_poc_s1.len();
        let ref_total = ref_num_neg + ref_num_pos;

        let mut used_flag = Vec::with_capacity(ref_total + 1);
        let mut use_delta = Vec::with_capacity(ref_total + 1);
        for _ in 0..=ref_total {
            let u = br.read_flag()?;
            let ud = if !u { br.read_flag()? } else { true };
            used_flag.push(u);
            use_delta.push(ud);
        }

        // ITU-T H.265 Equations (7-61) and (7-62).
        let mut delta_poc_s0 = Vec::new();
        let mut used_s0 = Vec::new();
        for j in (0..ref_num_pos).rev() {
            let idx = ref_num_neg + j;
            let d_poc = ref_rps.delta_poc_s1[j]
                .checked_add(delta_rps)
                .ok_or_else(|| invalid("st_ref_pic_set S0 dPoc overflow"))?;
            if d_poc < 0 && use_delta[idx] {
                delta_poc_s0.push(d_poc);
                used_s0.push(used_flag[idx]);
            }
        }
        if delta_rps < 0 && use_delta[ref_total] {
            delta_poc_s0.push(delta_rps);
            used_s0.push(used_flag[ref_total]);
        }
        for j in 0..ref_num_neg {
            let d_poc = ref_rps.delta_poc_s0[j]
                .checked_add(delta_rps)
                .ok_or_else(|| invalid("st_ref_pic_set S0 dPoc overflow"))?;
            if d_poc < 0 && use_delta[j] {
                delta_poc_s0.push(d_poc);
                used_s0.push(used_flag[j]);
            }
        }

        let mut delta_poc_s1 = Vec::new();
        let mut used_s1 = Vec::new();
        for j in (0..ref_num_neg).rev() {
            let d_poc = ref_rps.delta_poc_s0[j]
                .checked_add(delta_rps)
                .ok_or_else(|| invalid("st_ref_pic_set S1 dPoc overflow"))?;
            if d_poc > 0 && use_delta[j] {
                delta_poc_s1.push(d_poc);
                used_s1.push(used_flag[j]);
            }
        }
        if delta_rps > 0 && use_delta[ref_total] {
            delta_poc_s1.push(delta_rps);
            used_s1.push(used_flag[ref_total]);
        }
        for (j, &s1) in ref_rps.delta_poc_s1.iter().enumerate() {
            let idx = ref_num_neg + j;
            let d_poc = s1
                .checked_add(delta_rps)
                .ok_or_else(|| invalid("st_ref_pic_set S1 dPoc overflow"))?;
            if d_poc > 0 && use_delta[idx] {
                delta_poc_s1.push(d_poc);
                used_s1.push(used_flag[idx]);
            }
        }

        if delta_poc_s0.len() + delta_poc_s1.len() > MAX_HEVC_DPB_FRAMES {
            return Err(invalid(
                "derived short-term RPS exceeds 16 reference pictures",
            ));
        }

        Ok(ShortTermRps {
            delta_poc_s0,
            used_s0,
            delta_poc_s1,
            used_s1,
        })
    } else {
        let num_neg = br.read_ue()? as usize;
        let num_pos = br.read_ue()? as usize;
        if num_neg.saturating_add(num_pos) > MAX_HEVC_DPB_FRAMES {
            return Err(invalid(
                "short-term RPS num_negative_pics + num_positive_pics exceeds 16",
            ));
        }

        let mut delta_poc_s0 = Vec::with_capacity(num_neg);
        let mut used_s0 = Vec::with_capacity(num_neg);
        let mut prev = 0_i32;
        for _ in 0..num_neg {
            let d_minus1 = br.read_ue()?;
            if d_minus1 > 32767 {
                return Err(invalid("delta_poc_s0_minus1 exceeds 32767"));
            }
            prev = prev
                .checked_sub((d_minus1 as i32) + 1)
                .ok_or_else(|| invalid("short-term RPS S0 delta POC underflow"))?;
            let used = br.read_flag()?;
            delta_poc_s0.push(prev);
            used_s0.push(used);
        }

        let mut delta_poc_s1 = Vec::with_capacity(num_pos);
        let mut used_s1 = Vec::with_capacity(num_pos);
        prev = 0;
        for _ in 0..num_pos {
            let d_minus1 = br.read_ue()?;
            if d_minus1 > 32767 {
                return Err(invalid("delta_poc_s1_minus1 exceeds 32767"));
            }
            prev = prev
                .checked_add((d_minus1 as i32) + 1)
                .ok_or_else(|| invalid("short-term RPS S1 delta POC overflow"))?;
            let used = br.read_flag()?;
            delta_poc_s1.push(prev);
            used_s1.push(used);
        }

        Ok(ShortTermRps {
            delta_poc_s0,
            used_s0,
            delta_poc_s1,
            used_s1,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// VPS (NAL unit type 32, ITU-T H.265 7.3.2.1)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcVps {
    pub vps_id: u8,
    pub max_layers_minus1: u8,
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting_flag: bool,
    pub ptl: ProfileTierLevel,
    pub max_dec_pic_buffering_minus1: [u8; 7],
    pub max_num_reorder_pics: [u8; 7],
}

impl HevcVps {
    pub(crate) fn parse(nal: &[u8]) -> Result<Self, CodecError> {
        let hdr = HevcNalHeader::parse(nal)?;
        if hdr.nal_unit_type != NAL_VPS {
            return Err(invalid("unexpected NAL type for HEVC VPS"));
        }
        let rbsp = strip_epb_bounded(&nal[2..], MAX_PARAM_SET_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let vps_id = br.read_bits(4)? as u8;
        let _base_layer_internal = br.read_flag()?;
        let _base_layer_available = br.read_flag()?;
        let max_layers_minus1 = br.read_bits(6)? as u8;
        let max_sub_layers_minus1 = br.read_bits(3)? as u8;
        if max_sub_layers_minus1 > 6 {
            return Err(invalid("vps_max_sub_layers_minus1 out of range 0..=6"));
        }
        let temporal_id_nesting_flag = br.read_flag()?;
        let _reserved_ffff = br.read_bits(16)?;
        let ptl = parse_profile_tier_level(&mut br, true, max_sub_layers_minus1)?;

        let sub_layer_ordering_present = br.read_flag()?;
        let start = if sub_layer_ordering_present {
            0
        } else {
            usize::from(max_sub_layers_minus1)
        };
        let mut max_dec_pic_buffering_minus1 = [0_u8; 7];
        let mut max_num_reorder_pics = [0_u8; 7];
        for i in start..=usize::from(max_sub_layers_minus1) {
            let dpb = br.read_ue()?;
            let reorder = br.read_ue()?;
            let _latency = br.read_ue()?;
            if dpb >= MAX_HEVC_DPB_FRAMES as u32 {
                return Err(invalid("vps_max_dec_pic_buffering_minus1 exceeds 15"));
            }
            if reorder > dpb {
                return Err(invalid(
                    "vps_max_num_reorder_pics exceeds vps_max_dec_pic_buffering_minus1",
                ));
            }
            max_dec_pic_buffering_minus1[i] = dpb as u8;
            max_num_reorder_pics[i] = reorder as u8;
        }
        if !sub_layer_ordering_present {
            let last = usize::from(max_sub_layers_minus1);
            for i in 0..last {
                max_dec_pic_buffering_minus1[i] = max_dec_pic_buffering_minus1[last];
                max_num_reorder_pics[i] = max_num_reorder_pics[last];
            }
        }

        Ok(Self {
            vps_id,
            max_layers_minus1,
            max_sub_layers_minus1,
            temporal_id_nesting_flag,
            ptl,
            max_dec_pic_buffering_minus1,
            max_num_reorder_pics,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// SPS (NAL unit type 33, ITU-T H.265 7.3.2.2.1)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcSps {
    pub vps_id: u8,
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting_flag: bool,
    pub ptl: ProfileTierLevel,
    pub sps_id: u8,
    pub chroma_format_idc: u8,
    pub separate_colour_plane_flag: bool,
    pub pic_width_in_luma_samples: u16,
    pub pic_height_in_luma_samples: u16,
    pub display_width: u32,
    pub display_height: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub max_dec_pic_buffering_minus1: [u8; 7],
    pub max_num_reorder_pics: [u8; 7],
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_luma_transform_block_size_minus2: u8,
    pub log2_diff_max_min_luma_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub scaling_list_enabled_flag: bool,
    pub scaling_lists: HevcScalingLists,
    pub amp_enabled_flag: bool,
    pub sample_adaptive_offset_enabled_flag: bool,
    pub pcm_enabled_flag: bool,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub pcm_loop_filter_disabled_flag: bool,
    pub st_rps: Vec<ShortTermRps>,
    pub long_term_ref_pics_present_flag: bool,
    pub lt_ref_pic_poc_lsb_sps: Vec<u32>,
    pub used_by_curr_pic_lt_sps_flag: Vec<bool>,
    pub sps_temporal_mvp_enabled_flag: bool,
    pub strong_intra_smoothing_enabled_flag: bool,
    pub sps_range_extension_flag: bool,
    pub sps_multilayer_extension_flag: bool,
    pub sps_3d_extension_flag: bool,
    pub sps_scc_extension_flag: bool,
}

impl HevcSps {
    pub(crate) fn parse(nal: &[u8]) -> Result<Self, CodecError> {
        let hdr = HevcNalHeader::parse(nal)?;
        if hdr.nal_unit_type != NAL_SPS {
            return Err(invalid("unexpected NAL type for HEVC SPS"));
        }
        let rbsp = strip_epb_bounded(&nal[2..], MAX_PARAM_SET_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let vps_id = br.read_bits(4)? as u8;
        let max_sub_layers_minus1 = br.read_bits(3)? as u8;
        if max_sub_layers_minus1 > 6 {
            return Err(invalid("sps_max_sub_layers_minus1 out of range 0..=6"));
        }
        let temporal_id_nesting_flag = br.read_flag()?;
        let ptl = parse_profile_tier_level(&mut br, true, max_sub_layers_minus1)?;

        let sps_id_u32 = br.read_ue()?;
        if sps_id_u32 > 15 {
            return Err(invalid(format!(
                "HEVC SPS id {sps_id_u32} out of range 0..=15"
            )));
        }
        let sps_id = sps_id_u32 as u8;

        let chroma_format_idc_u32 = br.read_ue()?;
        if chroma_format_idc_u32 > 3 {
            return Err(invalid(format!(
                "HEVC chroma_format_idc {chroma_format_idc_u32} out of range 0..=3"
            )));
        }
        let chroma_format_idc = chroma_format_idc_u32 as u8;
        let separate_colour_plane_flag = if chroma_format_idc == 3 {
            br.read_flag()?
        } else {
            false
        };

        let pic_w_u32 = br.read_ue()?;
        let pic_h_u32 = br.read_ue()?;
        if pic_w_u32 == 0 || pic_h_u32 == 0 {
            return Err(invalid("HEVC SPS coded dimensions are zero"));
        }
        let pic_width_in_luma_samples = u16::try_from(pic_w_u32)
            .map_err(|_| invalid("pic_width_in_luma_samples overflows u16"))?;
        let pic_height_in_luma_samples = u16::try_from(pic_h_u32)
            .map_err(|_| invalid("pic_height_in_luma_samples overflows u16"))?;

        let conformance_window_flag = br.read_flag()?;
        let mut display_width = pic_w_u32;
        let mut display_height = pic_h_u32;
        let mut crop_left = 0_u32;
        let mut crop_top = 0_u32;
        if conformance_window_flag {
            let left = br.read_ue()?;
            let right = br.read_ue()?;
            let top = br.read_ue()?;
            let bottom = br.read_ue()?;
            let (sub_width_c, sub_height_c) = match chroma_format_idc {
                1 => (2_u32, 2_u32),
                2 => (2_u32, 1_u32),
                0 | 3 => (1_u32, 1_u32),
                _ => return Err(invalid("invalid chroma_format_idc")),
            };
            crop_left = left
                .checked_mul(sub_width_c)
                .ok_or_else(|| invalid("HEVC conf_win_left_offset overflow"))?;
            let crop_right = right
                .checked_mul(sub_width_c)
                .ok_or_else(|| invalid("HEVC conf_win_right_offset overflow"))?;
            crop_top = top
                .checked_mul(sub_height_c)
                .ok_or_else(|| invalid("HEVC conf_win_top_offset overflow"))?;
            let crop_bottom = bottom
                .checked_mul(sub_height_c)
                .ok_or_else(|| invalid("HEVC conf_win_bottom_offset overflow"))?;
            let crop_h = crop_left
                .checked_add(crop_right)
                .ok_or_else(|| invalid("HEVC horizontal conformance crop overflow"))?;
            let crop_v = crop_top
                .checked_add(crop_bottom)
                .ok_or_else(|| invalid("HEVC vertical conformance crop overflow"))?;
            display_width = pic_w_u32
                .checked_sub(crop_h)
                .ok_or_else(|| invalid("HEVC horizontal conformance crop exceeds coded width"))?;
            display_height = pic_h_u32
                .checked_sub(crop_v)
                .ok_or_else(|| invalid("HEVC vertical conformance crop exceeds coded height"))?;
            if display_width == 0 || display_height == 0 {
                return Err(invalid("HEVC cropped display dimensions are zero"));
            }
        }

        let bdl = br.read_ue()?;
        let bdc = br.read_ue()?;
        if bdl > 8 || bdc > 8 {
            return Err(invalid("HEVC bit_depth_*_minus8 out of range 0..=8"));
        }
        let bit_depth_luma_minus8 = bdl as u8;
        let bit_depth_chroma_minus8 = bdc as u8;

        let log2_max_poc = br.read_ue()?;
        if log2_max_poc > 12 {
            return Err(invalid(
                "HEVC log2_max_pic_order_cnt_lsb_minus4 out of range 0..=12",
            ));
        }
        let log2_max_pic_order_cnt_lsb_minus4 = log2_max_poc as u8;

        let sub_layer_ordering_present = br.read_flag()?;
        let start = if sub_layer_ordering_present {
            0
        } else {
            usize::from(max_sub_layers_minus1)
        };
        let mut max_dec_pic_buffering_minus1 = [0_u8; 7];
        let mut max_num_reorder_pics = [0_u8; 7];
        for i in start..=usize::from(max_sub_layers_minus1) {
            let dpb = br.read_ue()?;
            let reorder = br.read_ue()?;
            let _latency = br.read_ue()?;
            if dpb >= MAX_HEVC_DPB_FRAMES as u32 {
                return Err(invalid("sps_max_dec_pic_buffering_minus1 exceeds 15"));
            }
            if reorder > dpb {
                return Err(invalid(
                    "sps_max_num_reorder_pics exceeds sps_max_dec_pic_buffering_minus1",
                ));
            }
            max_dec_pic_buffering_minus1[i] = dpb as u8;
            max_num_reorder_pics[i] = reorder as u8;
        }
        if !sub_layer_ordering_present {
            let last = usize::from(max_sub_layers_minus1);
            for i in 0..last {
                max_dec_pic_buffering_minus1[i] = max_dec_pic_buffering_minus1[last];
                max_num_reorder_pics[i] = max_num_reorder_pics[last];
            }
        }

        let log2_min_cb_m3 = br.read_ue()?;
        let log2_diff_cb = br.read_ue()?;
        if log2_min_cb_m3 > 3 || log2_diff_cb > 3 {
            return Err(invalid("HEVC coding block size parameters out of range"));
        }
        let min_cb_log2 = log2_min_cb_m3 + 3;
        let ctb_log2 = min_cb_log2 + log2_diff_cb;
        if !(4..=6).contains(&ctb_log2) {
            return Err(invalid(format!(
                "HEVC CtbLog2SizeY {ctb_log2} outside spec range 4..=6"
            )));
        }
        let min_cb_size = 1_u32 << min_cb_log2;
        if pic_w_u32 % min_cb_size != 0 || pic_h_u32 % min_cb_size != 0 {
            return Err(invalid(format!(
                "HEVC picture size {pic_w_u32}x{pic_h_u32} is not a multiple of MinCbSizeY ({min_cb_size})"
            )));
        }

        let log2_min_tb_m2 = br.read_ue()?;
        let log2_diff_tb = br.read_ue()?;
        if log2_min_tb_m2 > 3 || log2_diff_tb > 3 {
            return Err(invalid("HEVC transform block size parameters out of range"));
        }
        let min_tb_log2 = log2_min_tb_m2 + 2;
        let max_tb_log2 = min_tb_log2 + log2_diff_tb;
        if min_tb_log2 >= min_cb_log2 || max_tb_log2 > ctb_log2.min(5) {
            return Err(invalid("HEVC transform block size violates CB constraints"));
        }

        let max_th_inter = br.read_ue()?;
        let max_th_intra = br.read_ue()?;
        let max_depth = ctb_log2 - min_tb_log2;
        if max_th_inter > max_depth || max_th_intra > max_depth {
            return Err(invalid(
                "HEVC max_transform_hierarchy_depth exceeds ctb_log2 - min_tb_log2",
            ));
        }

        let scaling_list_enabled_flag = br.read_flag()?;
        let scaling_lists = if scaling_list_enabled_flag {
            let sps_sl_present = br.read_flag()?;
            if sps_sl_present {
                HevcScalingLists::parse(&mut br)?
            } else {
                HevcScalingLists::default_tables()
            }
        } else {
            HevcScalingLists::default_tables()
        };

        let amp_enabled_flag = br.read_flag()?;
        let sample_adaptive_offset_enabled_flag = br.read_flag()?;
        let pcm_enabled_flag = br.read_flag()?;

        let mut pcm_sample_bit_depth_luma_minus1 = 0_u8;
        let mut pcm_sample_bit_depth_chroma_minus1 = 0_u8;
        let mut log2_min_pcm_luma_coding_block_size_minus3 = 0_u8;
        let mut log2_diff_max_min_pcm_luma_coding_block_size = 0_u8;
        let mut pcm_loop_filter_disabled_flag = false;
        if pcm_enabled_flag {
            pcm_sample_bit_depth_luma_minus1 = br.read_bits(4)? as u8;
            pcm_sample_bit_depth_chroma_minus1 = br.read_bits(4)? as u8;
            let min_pcm = br.read_ue()?;
            let diff_pcm = br.read_ue()?;
            if min_pcm > 2 || diff_pcm > 2 || min_pcm + diff_pcm + 3 > 5 {
                return Err(invalid("HEVC PCM coding block size out of range"));
            }
            log2_min_pcm_luma_coding_block_size_minus3 = min_pcm as u8;
            log2_diff_max_min_pcm_luma_coding_block_size = diff_pcm as u8;
            pcm_loop_filter_disabled_flag = br.read_flag()?;
        }

        let num_st_rps = br.read_ue()? as usize;
        if num_st_rps > MAX_SHORT_TERM_RPS {
            return Err(invalid(format!(
                "HEVC num_short_term_ref_pic_sets {num_st_rps} exceeds 64"
            )));
        }
        let mut st_rps = Vec::with_capacity(num_st_rps);
        for i in 0..num_st_rps {
            let rps = parse_st_ref_pic_set(&mut br, i, num_st_rps, &st_rps)?;
            st_rps.push(rps);
        }

        let long_term_ref_pics_present_flag = br.read_flag()?;
        let mut lt_ref_pic_poc_lsb_sps = Vec::new();
        let mut used_by_curr_pic_lt_sps_flag = Vec::new();
        if long_term_ref_pics_present_flag {
            let num_lt = br.read_ue()? as usize;
            if num_lt > MAX_LONG_TERM_SPS {
                return Err(invalid(format!(
                    "HEVC num_long_term_ref_pics_sps {num_lt} exceeds 32"
                )));
            }
            let poc_bits = u32::from(log2_max_pic_order_cnt_lsb_minus4) + 4;
            lt_ref_pic_poc_lsb_sps.reserve(num_lt);
            used_by_curr_pic_lt_sps_flag.reserve(num_lt);
            for _ in 0..num_lt {
                lt_ref_pic_poc_lsb_sps.push(br.read_bits(poc_bits)?);
                used_by_curr_pic_lt_sps_flag.push(br.read_flag()?);
            }
        }

        let sps_temporal_mvp_enabled_flag = br.read_flag()?;
        let strong_intra_smoothing_enabled_flag = br.read_flag()?;

        let vui_parameters_present_flag = br.read_flag()?;
        if vui_parameters_present_flag {
            skip_vui_parameters(&mut br, max_sub_layers_minus1)?;
        }

        let sps_extension_present_flag = br.read_flag()?;
        let mut sps_range_extension_flag = false;
        let mut sps_multilayer_extension_flag = false;
        let mut sps_3d_extension_flag = false;
        let mut sps_scc_extension_flag = false;
        if sps_extension_present_flag {
            sps_range_extension_flag = br.read_flag()?;
            sps_multilayer_extension_flag = br.read_flag()?;
            sps_3d_extension_flag = br.read_flag()?;
            sps_scc_extension_flag = br.read_flag()?;
            let _sps_extension_4bits = br.read_bits(4)?;
        }

        Ok(Self {
            vps_id,
            max_sub_layers_minus1,
            temporal_id_nesting_flag,
            ptl,
            sps_id,
            chroma_format_idc,
            separate_colour_plane_flag,
            pic_width_in_luma_samples,
            pic_height_in_luma_samples,
            display_width,
            display_height,
            crop_left,
            crop_top,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            log2_max_pic_order_cnt_lsb_minus4,
            max_dec_pic_buffering_minus1,
            max_num_reorder_pics,
            log2_min_luma_coding_block_size_minus3: log2_min_cb_m3 as u8,
            log2_diff_max_min_luma_coding_block_size: log2_diff_cb as u8,
            log2_min_luma_transform_block_size_minus2: log2_min_tb_m2 as u8,
            log2_diff_max_min_luma_transform_block_size: log2_diff_tb as u8,
            max_transform_hierarchy_depth_inter: max_th_inter as u8,
            max_transform_hierarchy_depth_intra: max_th_intra as u8,
            scaling_list_enabled_flag,
            scaling_lists,
            amp_enabled_flag,
            sample_adaptive_offset_enabled_flag,
            pcm_enabled_flag,
            pcm_sample_bit_depth_luma_minus1,
            pcm_sample_bit_depth_chroma_minus1,
            log2_min_pcm_luma_coding_block_size_minus3,
            log2_diff_max_min_pcm_luma_coding_block_size,
            pcm_loop_filter_disabled_flag,
            st_rps,
            long_term_ref_pics_present_flag,
            lt_ref_pic_poc_lsb_sps,
            used_by_curr_pic_lt_sps_flag,
            sps_temporal_mvp_enabled_flag,
            strong_intra_smoothing_enabled_flag,
            sps_range_extension_flag,
            sps_multilayer_extension_flag,
            sps_3d_extension_flag,
            sps_scc_extension_flag,
        })
    }

    /// Validates that this SPS fits 8-bit 4:2:0 HEVC Main (`VAProfileHEVCMain`).
    pub(crate) fn check_vaapi_main_8bit(&self) -> Result<(), CodecError> {
        // ITU-T H.265 Annex A: Main profile (`general_profile_idc == 1`), Main Still Picture (`3`),
        // or Main-compatible (`general_profile_compatibility_flag[1]`, bit 30 of the MSB-first
        // 32-bit compatibility mask) with `general_profile_space == 0`.
        let main_compat = (self.ptl.general_profile_compatibility_flags & (1_u32 << 30)) != 0;
        let is_main_profile = self.ptl.general_profile_space == 0
            && (matches!(self.ptl.general_profile_idc, 1 | 3) || main_compat);
        if !is_main_profile {
            return Err(unsupported(format!(
                "VA-API HEVC Main requires Main profile (idc=1/3 or Main compatibility flag), got space={} idc={} compat=0x{:08x}",
                self.ptl.general_profile_space,
                self.ptl.general_profile_idc,
                self.ptl.general_profile_compatibility_flags
            )));
        }
        if self.sps_range_extension_flag
            || self.sps_multilayer_extension_flag
            || self.sps_3d_extension_flag
            || self.sps_scc_extension_flag
        {
            return Err(unsupported(format!(
                "VA-API HEVC Main does not support SPS extensions (range={}, multilayer={}, 3d={}, scc={})",
                self.sps_range_extension_flag,
                self.sps_multilayer_extension_flag,
                self.sps_3d_extension_flag,
                self.sps_scc_extension_flag
            )));
        }
        if self.chroma_format_idc != 1 || self.separate_colour_plane_flag {
            return Err(unsupported(format!(
                "VA-API HEVC Main requires 4:2:0 chroma (chroma_format_idc=1), got chroma_format_idc={} separate_colour_plane={}",
                self.chroma_format_idc, self.separate_colour_plane_flag
            )));
        }
        if self.bit_depth_luma_minus8 != 0 || self.bit_depth_chroma_minus8 != 0 {
            return Err(unsupported(format!(
                "VA-API HEVC Main 8-bit decode does not support {}-bit luma / {}-bit chroma",
                8 + self.bit_depth_luma_minus8,
                8 + self.bit_depth_chroma_minus8
            )));
        }
        Ok(())
    }

    pub(crate) const fn chroma_array_type(&self) -> u8 {
        if self.separate_colour_plane_flag {
            0
        } else {
            self.chroma_format_idc
        }
    }

    pub(crate) const fn ctb_log2_size_y(&self) -> u32 {
        (self.log2_min_luma_coding_block_size_minus3 as u32)
            + 3
            + (self.log2_diff_max_min_luma_coding_block_size as u32)
    }

    pub(crate) const fn ctb_size_y(&self) -> u32 {
        1_u32 << self.ctb_log2_size_y()
    }

    pub(crate) const fn pic_width_in_ctbs_y(&self) -> u32 {
        (self.pic_width_in_luma_samples as u32).div_ceil(self.ctb_size_y())
    }

    pub(crate) const fn pic_height_in_ctbs_y(&self) -> u32 {
        (self.pic_height_in_luma_samples as u32).div_ceil(self.ctb_size_y())
    }

    pub(crate) const fn pic_size_in_ctbs_y(&self) -> u32 {
        self.pic_width_in_ctbs_y() * self.pic_height_in_ctbs_y()
    }

    pub(crate) const fn coded_width(&self) -> u32 {
        self.pic_width_in_luma_samples as u32
    }

    pub(crate) const fn coded_height(&self) -> u32 {
        self.pic_height_in_luma_samples as u32
    }

    pub(crate) const fn max_poc_lsb(&self) -> i32 {
        1_i32 << (self.log2_max_pic_order_cnt_lsb_minus4 + 4)
    }

    pub(crate) fn reorder_depth(&self) -> usize {
        usize::from(self.max_num_reorder_pics[usize::from(self.max_sub_layers_minus1)])
    }

    pub(crate) fn dpb_size(&self) -> usize {
        usize::from(self.max_dec_pic_buffering_minus1[usize::from(self.max_sub_layers_minus1)]) + 1
    }
}

/// Skips `sub_layer_hrd_parameters()` per ITU-T H.265 E.2.3.
fn skip_sub_layer_hrd_parameters(
    br: &mut RbspReader<'_>,
    cpb_cnt_minus1: usize,
    sub_pic_hrd_params_present_flag: bool,
) -> Result<(), CodecError> {
    for _ in 0..=cpb_cnt_minus1 {
        let _bit_rate_value_minus1 = br.read_ue()?;
        let _cpb_size_value_minus1 = br.read_ue()?;
        if sub_pic_hrd_params_present_flag {
            let _cpb_size_du_value_minus1 = br.read_ue()?;
            let _bit_rate_du_value_minus1 = br.read_ue()?;
        }
        let _cbr_flag = br.read_flag()?;
    }
    Ok(())
}

/// Skips `hrd_parameters()` per ITU-T H.265 E.2.2.
fn skip_hrd_parameters(
    br: &mut RbspReader<'_>,
    common_inf_present_flag: bool,
    max_num_sub_layers_minus1: u8,
) -> Result<(), CodecError> {
    let mut nal_hrd_present = false;
    let mut vcl_hrd_present = false;
    let mut sub_pic_hrd_present = false;
    if common_inf_present_flag {
        nal_hrd_present = br.read_flag()?;
        vcl_hrd_present = br.read_flag()?;
        if nal_hrd_present || vcl_hrd_present {
            sub_pic_hrd_present = br.read_flag()?;
            if sub_pic_hrd_present {
                let _tick_divisor_minus2 = br.read_bits(8)?;
                let _du_cpb_removal_delay_inc_len_m1 = br.read_bits(5)?;
                let _sub_pic_cpb_params_in_pic_timing_sei = br.read_flag()?;
                let _dpb_output_delay_du_len_m1 = br.read_bits(5)?;
            }
            let _bit_rate_scale = br.read_bits(4)?;
            let _cpb_size_scale = br.read_bits(4)?;
            if sub_pic_hrd_present {
                let _cpb_size_du_scale = br.read_bits(4)?;
            }
            let _initial_cpb_removal_delay_len_m1 = br.read_bits(5)?;
            let _au_cpb_removal_delay_len_m1 = br.read_bits(5)?;
            let _dpb_output_delay_len_m1 = br.read_bits(5)?;
        }
    }
    for _ in 0..=usize::from(max_num_sub_layers_minus1) {
        let fixed_pic_rate_general = br.read_flag()?;
        let fixed_pic_rate_within_cvs = if !fixed_pic_rate_general {
            br.read_flag()?
        } else {
            true
        };
        let low_delay_hrd = if fixed_pic_rate_within_cvs {
            let _elemental_duration_in_tc_minus1 = br.read_ue()?;
            false
        } else {
            br.read_flag()?
        };
        let cpb_cnt_minus1 = if !low_delay_hrd {
            let c = br.read_ue()? as usize;
            if c > 31 {
                return Err(invalid("HEVC HRD cpb_cnt_minus1 exceeds 31"));
            }
            c
        } else {
            0
        };
        if nal_hrd_present {
            skip_sub_layer_hrd_parameters(br, cpb_cnt_minus1, sub_pic_hrd_present)?;
        }
        if vcl_hrd_present {
            skip_sub_layer_hrd_parameters(br, cpb_cnt_minus1, sub_pic_hrd_present)?;
        }
    }
    Ok(())
}

/// Skips `vui_parameters()` per ITU-T H.265 E.2.1 so SPS extension flags can be read cleanly.
fn skip_vui_parameters(
    br: &mut RbspReader<'_>,
    max_num_sub_layers_minus1: u8,
) -> Result<(), CodecError> {
    if br.read_flag()? {
        // aspect_ratio_info_present_flag
        let aspect_ratio_idc = br.read_bits(8)?;
        if aspect_ratio_idc == 255 {
            let _sar_width = br.read_bits(16)?;
            let _sar_height = br.read_bits(16)?;
        }
    }
    if br.read_flag()? {
        // overscan_info_present_flag
        let _overscan_appropriate = br.read_flag()?;
    }
    if br.read_flag()? {
        // video_signal_type_present_flag
        let _video_format = br.read_bits(3)?;
        let _video_full_range = br.read_flag()?;
        if br.read_flag()? {
            // colour_description_present_flag
            let _colour_primaries = br.read_bits(8)?;
            let _transfer_characteristics = br.read_bits(8)?;
            let _matrix_coeffs = br.read_bits(8)?;
        }
    }
    if br.read_flag()? {
        // chroma_loc_info_present_flag
        let _top = br.read_ue()?;
        let _bottom = br.read_ue()?;
    }
    let _neutral_chroma_indication = br.read_flag()?;
    let _field_seq = br.read_flag()?;
    let _frame_field_info_present = br.read_flag()?;
    if br.read_flag()? {
        // default_display_window_flag
        let _left = br.read_ue()?;
        let _right = br.read_ue()?;
        let _top = br.read_ue()?;
        let _bottom = br.read_ue()?;
    }
    if br.read_flag()? {
        // vui_timing_info_present_flag
        let _num_units_in_tick = br.read_bits(32)?;
        let _time_scale = br.read_bits(32)?;
        if br.read_flag()? {
            // vui_poc_proportional_to_timing_flag
            let _num_ticks_poc_diff_one_minus1 = br.read_ue()?;
        }
        if br.read_flag()? {
            // vui_hrd_parameters_present_flag
            skip_hrd_parameters(br, true, max_num_sub_layers_minus1)?;
        }
    }
    if br.read_flag()? {
        // bitstream_restriction_flag
        let _tiles_fixed_structure = br.read_flag()?;
        let _motion_vectors_over_pic_boundaries = br.read_flag()?;
        let _restricted_ref_pic_lists = br.read_flag()?;
        let _min_spatial_segmentation_idc = br.read_ue()?;
        let _max_bytes_per_pic_denom = br.read_ue()?;
        let _max_bits_per_min_cu_denom = br.read_ue()?;
        let _log2_max_mv_length_horizontal = br.read_ue()?;
        let _log2_max_mv_length_vertical = br.read_ue()?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// PPS (NAL unit type 34, ITU-T H.265 7.3.2.3.1)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcPps {
    pub pps_id: u8,
    pub sps_id: u8,
    pub dependent_slice_segments_enabled_flag: bool,
    pub output_flag_present_flag: bool,
    pub num_extra_slice_header_bits: u8,
    pub sign_data_hiding_enabled_flag: bool,
    pub cabac_init_present_flag: bool,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub init_qp_minus26: i8,
    pub constrained_intra_pred_flag: bool,
    pub transform_skip_enabled_flag: bool,
    pub cu_qp_delta_enabled_flag: bool,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub pps_slice_chroma_qp_offsets_present_flag: bool,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_flag: bool,
    pub transquant_bypass_enabled_flag: bool,
    pub tiles_enabled_flag: bool,
    pub entropy_coding_sync_enabled_flag: bool,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub uniform_spacing_flag: bool,
    pub column_width_minus1: [u16; MAX_TILE_COLUMNS],
    pub row_height_minus1: [u16; MAX_TILE_ROWS],
    pub loop_filter_across_tiles_enabled_flag: bool,
    pub pps_loop_filter_across_slices_enabled_flag: bool,
    pub deblocking_filter_override_enabled_flag: bool,
    pub pps_deblocking_filter_disabled_flag: bool,
    pub pps_beta_offset_div2: i8,
    pub pps_tc_offset_div2: i8,
    pub scaling_lists: Option<HevcScalingLists>,
    pub lists_modification_present_flag: bool,
    pub log2_parallel_merge_level_minus2: u8,
    pub slice_segment_header_extension_present_flag: bool,
    pub pps_range_extension_flag: bool,
    pub pps_multilayer_extension_flag: bool,
    pub pps_3d_extension_flag: bool,
    pub pps_scc_extension_flag: bool,
}

impl HevcPps {
    pub(crate) fn parse(nal: &[u8]) -> Result<Self, CodecError> {
        let hdr = HevcNalHeader::parse(nal)?;
        if hdr.nal_unit_type != NAL_PPS {
            return Err(invalid("unexpected NAL type for HEVC PPS"));
        }
        let rbsp = strip_epb_bounded(&nal[2..], MAX_PARAM_SET_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let pps_id_u32 = br.read_ue()?;
        if pps_id_u32 > 63 {
            return Err(invalid(format!(
                "HEVC PPS id {pps_id_u32} out of range 0..=63"
            )));
        }
        let sps_id_u32 = br.read_ue()?;
        if sps_id_u32 > 15 {
            return Err(invalid(format!(
                "HEVC PPS sps_id {sps_id_u32} out of range 0..=15"
            )));
        }

        let dependent_slice_segments_enabled_flag = br.read_flag()?;
        let output_flag_present_flag = br.read_flag()?;
        let num_extra_slice_header_bits = br.read_bits(3)? as u8;
        let sign_data_hiding_enabled_flag = br.read_flag()?;
        let cabac_init_present_flag = br.read_flag()?;

        let l0_def = br.read_ue()?;
        let l1_def = br.read_ue()?;
        if l0_def > 14 || l1_def > 14 {
            return Err(invalid(
                "HEVC num_ref_idx_l{0,1}_default_active_minus1 exceeds 14",
            ));
        }

        let init_qp_i32 = br.read_se()?;
        if !(-62..=25).contains(&init_qp_i32) {
            return Err(invalid("HEVC init_qp_minus26 out of range [-62, 25]"));
        }

        let constrained_intra_pred_flag = br.read_flag()?;
        let transform_skip_enabled_flag = br.read_flag()?;
        let cu_qp_delta_enabled_flag = br.read_flag()?;
        let diff_cu_qp_delta_depth = if cu_qp_delta_enabled_flag {
            let d = br.read_ue()?;
            if d > 3 {
                return Err(invalid("HEVC diff_cu_qp_delta_depth exceeds 3"));
            }
            d as u8
        } else {
            0
        };

        let cb_off = br.read_se()?;
        let cr_off = br.read_se()?;
        if !(-12..=12).contains(&cb_off) || !(-12..=12).contains(&cr_off) {
            return Err(invalid("HEVC pps_cb/cr_qp_offset out of range [-12, 12]"));
        }
        let pps_slice_chroma_qp_offsets_present_flag = br.read_flag()?;
        let weighted_pred_flag = br.read_flag()?;
        let weighted_bipred_flag = br.read_flag()?;
        let transquant_bypass_enabled_flag = br.read_flag()?;
        let tiles_enabled_flag = br.read_flag()?;
        let entropy_coding_sync_enabled_flag = br.read_flag()?;

        let mut num_tile_columns_minus1 = 0_u8;
        let mut num_tile_rows_minus1 = 0_u8;
        let mut uniform_spacing_flag = true;
        let mut column_width_minus1 = [0_u16; MAX_TILE_COLUMNS];
        let mut row_height_minus1 = [0_u16; MAX_TILE_ROWS];
        let mut loop_filter_across_tiles_enabled_flag = true;

        if tiles_enabled_flag {
            let cols = br.read_ue()?;
            let rows = br.read_ue()?;
            if cols as usize > MAX_TILE_COLUMNS || rows as usize > MAX_TILE_ROWS {
                return Err(invalid(format!(
                    "HEVC tile grid ({cols}+1)x({rows}+1) exceeds VA-API limits"
                )));
            }
            num_tile_columns_minus1 = cols as u8;
            num_tile_rows_minus1 = rows as u8;
            uniform_spacing_flag = br.read_flag()?;
            if !uniform_spacing_flag {
                for slot in column_width_minus1.iter_mut().take(cols as usize) {
                    let w = br.read_ue()?;
                    *slot = u16::try_from(w)
                        .map_err(|_| invalid("HEVC column_width_minus1 overflows u16"))?;
                }
                for slot in row_height_minus1.iter_mut().take(rows as usize) {
                    let h = br.read_ue()?;
                    *slot = u16::try_from(h)
                        .map_err(|_| invalid("HEVC row_height_minus1 overflows u16"))?;
                }
            }
            loop_filter_across_tiles_enabled_flag = br.read_flag()?;
        }

        let pps_loop_filter_across_slices_enabled_flag = br.read_flag()?;
        let deblocking_control = br.read_flag()?;
        let mut deblocking_filter_override_enabled_flag = false;
        let mut pps_deblocking_filter_disabled_flag = false;
        let mut pps_beta_offset_div2 = 0_i8;
        let mut pps_tc_offset_div2 = 0_i8;
        if deblocking_control {
            deblocking_filter_override_enabled_flag = br.read_flag()?;
            pps_deblocking_filter_disabled_flag = br.read_flag()?;
            if !pps_deblocking_filter_disabled_flag {
                let beta = br.read_se()?;
                let tc = br.read_se()?;
                if !(-6..=6).contains(&beta) || !(-6..=6).contains(&tc) {
                    return Err(invalid("HEVC pps_beta/tc_offset_div2 out of range [-6, 6]"));
                }
                pps_beta_offset_div2 = beta as i8;
                pps_tc_offset_div2 = tc as i8;
            }
        }

        let pps_sl_present = br.read_flag()?;
        let scaling_lists = if pps_sl_present {
            Some(HevcScalingLists::parse(&mut br)?)
        } else {
            None
        };

        let lists_modification_present_flag = br.read_flag()?;
        let log2_par_merge = br.read_ue()?;
        if log2_par_merge > 4 {
            return Err(invalid("HEVC log2_parallel_merge_level_minus2 exceeds 4"));
        }
        let slice_segment_header_extension_present_flag = br.read_flag()?;

        let pps_extension_present_flag = br.read_flag()?;
        let mut pps_range_extension_flag = false;
        let mut pps_multilayer_extension_flag = false;
        let mut pps_3d_extension_flag = false;
        let mut pps_scc_extension_flag = false;
        if pps_extension_present_flag {
            pps_range_extension_flag = br.read_flag()?;
            pps_multilayer_extension_flag = br.read_flag()?;
            pps_3d_extension_flag = br.read_flag()?;
            pps_scc_extension_flag = br.read_flag()?;
            let _pps_extension_4bits = br.read_bits(4)?;
        }

        Ok(Self {
            pps_id: pps_id_u32 as u8,
            sps_id: sps_id_u32 as u8,
            dependent_slice_segments_enabled_flag,
            output_flag_present_flag,
            num_extra_slice_header_bits,
            sign_data_hiding_enabled_flag,
            cabac_init_present_flag,
            num_ref_idx_l0_default_active_minus1: l0_def as u8,
            num_ref_idx_l1_default_active_minus1: l1_def as u8,
            init_qp_minus26: init_qp_i32 as i8,
            constrained_intra_pred_flag,
            transform_skip_enabled_flag,
            cu_qp_delta_enabled_flag,
            diff_cu_qp_delta_depth,
            pps_cb_qp_offset: cb_off as i8,
            pps_cr_qp_offset: cr_off as i8,
            pps_slice_chroma_qp_offsets_present_flag,
            weighted_pred_flag,
            weighted_bipred_flag,
            transquant_bypass_enabled_flag,
            tiles_enabled_flag,
            entropy_coding_sync_enabled_flag,
            num_tile_columns_minus1,
            num_tile_rows_minus1,
            uniform_spacing_flag,
            column_width_minus1,
            row_height_minus1,
            loop_filter_across_tiles_enabled_flag,
            pps_loop_filter_across_slices_enabled_flag,
            deblocking_filter_override_enabled_flag,
            pps_deblocking_filter_disabled_flag,
            pps_beta_offset_div2,
            pps_tc_offset_div2,
            scaling_lists,
            lists_modification_present_flag,
            log2_parallel_merge_level_minus2: log2_par_merge as u8,
            slice_segment_header_extension_present_flag,
            pps_range_extension_flag,
            pps_multilayer_extension_flag,
            pps_3d_extension_flag,
            pps_scc_extension_flag,
        })
    }

    /// Validates that this PPS uses only HEVC Main tools (`VAProfileHEVCMain`).
    pub(crate) fn check_vaapi_main_8bit(&self) -> Result<(), CodecError> {
        if self.pps_range_extension_flag
            || self.pps_multilayer_extension_flag
            || self.pps_3d_extension_flag
            || self.pps_scc_extension_flag
        {
            return Err(unsupported(format!(
                "VA-API HEVC Main does not support PPS extensions (range={}, multilayer={}, 3d={}, scc={})",
                self.pps_range_extension_flag,
                self.pps_multilayer_extension_flag,
                self.pps_3d_extension_flag,
                self.pps_scc_extension_flag
            )));
        }
        Ok(())
    }

    /// Resolves VA-API `column_width_minus1[19]` and `row_height_minus1[21]`, filling uniform
    /// tile widths/heights per ITU-T H.265 6.5.1 when `uniform_spacing_flag == 1`.
    pub(crate) fn resolved_tile_dims(
        &self,
        sps: &HevcSps,
    ) -> Result<([u16; MAX_TILE_COLUMNS], [u16; MAX_TILE_ROWS]), CodecError> {
        if !self.tiles_enabled_flag {
            return Ok(([0; MAX_TILE_COLUMNS], [0; MAX_TILE_ROWS]));
        }
        let num_cols = usize::from(self.num_tile_columns_minus1) + 1;
        let num_rows = usize::from(self.num_tile_rows_minus1) + 1;
        let pic_w_ctb = sps.pic_width_in_ctbs_y() as usize;
        let pic_h_ctb = sps.pic_height_in_ctbs_y() as usize;
        if num_cols > pic_w_ctb || num_rows > pic_h_ctb {
            return Err(invalid("HEVC tile count exceeds picture CTB dimensions"));
        }

        let mut col_w = [0_u16; MAX_TILE_COLUMNS];
        let mut row_h = [0_u16; MAX_TILE_ROWS];
        if self.uniform_spacing_flag {
            for (i, slot) in col_w
                .iter_mut()
                .enumerate()
                .take(usize::from(self.num_tile_columns_minus1))
            {
                let width = ((i + 1) * pic_w_ctb) / num_cols - (i * pic_w_ctb) / num_cols;
                *slot = u16::try_from(width.saturating_sub(1))
                    .map_err(|_| invalid("tile column width overflows u16"))?;
            }
            for (i, slot) in row_h
                .iter_mut()
                .enumerate()
                .take(usize::from(self.num_tile_rows_minus1))
            {
                let height = ((i + 1) * pic_h_ctb) / num_rows - (i * pic_h_ctb) / num_rows;
                *slot = u16::try_from(height.saturating_sub(1))
                    .map_err(|_| invalid("tile row height overflows u16"))?;
            }
        } else {
            col_w = self.column_width_minus1;
            row_h = self.row_height_minus1;
            let used_w: usize = col_w[..usize::from(self.num_tile_columns_minus1)]
                .iter()
                .map(|&v| usize::from(v) + 1)
                .sum();
            let used_h: usize = row_h[..usize::from(self.num_tile_rows_minus1)]
                .iter()
                .map(|&v| usize::from(v) + 1)
                .sum();
            if used_w >= pic_w_ctb || used_h >= pic_h_ctb {
                return Err(invalid(
                    "HEVC non-uniform tile widths/heights exceed picture",
                ));
            }
        }
        Ok((col_w, row_h))
    }

    pub(crate) fn effective_scaling_lists<'a>(&'a self, sps: &'a HevcSps) -> &'a HevcScalingLists {
        self.scaling_lists.as_ref().unwrap_or(&sps.scaling_lists)
    }
}

// ---------------------------------------------------------------------------------------------
// Slice Segment Header (ITU-T H.265 7.3.6.1)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HevcLongTermEntry {
    pub poc_lsb_lt: u32,
    pub used_by_curr_pic_lt: bool,
    pub delta_poc_msb_present: bool,
    pub delta_poc_msb_cycle_lt: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcPredWeightTable {
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    pub delta_luma_weight_l0: [i8; MAX_HEVC_REF_FRAMES],
    pub luma_offset_l0: [i8; MAX_HEVC_REF_FRAMES],
    pub delta_chroma_weight_l0: [[i8; 2]; MAX_HEVC_REF_FRAMES],
    pub chroma_offset_l0: [[i8; 2]; MAX_HEVC_REF_FRAMES],
    pub delta_luma_weight_l1: [i8; MAX_HEVC_REF_FRAMES],
    pub luma_offset_l1: [i8; MAX_HEVC_REF_FRAMES],
    pub delta_chroma_weight_l1: [[i8; 2]; MAX_HEVC_REF_FRAMES],
    pub chroma_offset_l1: [[i8; 2]; MAX_HEVC_REF_FRAMES],
}

impl Default for HevcPredWeightTable {
    fn default() -> Self {
        Self {
            luma_log2_weight_denom: 0,
            delta_chroma_log2_weight_denom: 0,
            delta_luma_weight_l0: [0; MAX_HEVC_REF_FRAMES],
            luma_offset_l0: [0; MAX_HEVC_REF_FRAMES],
            delta_chroma_weight_l0: [[0; 2]; MAX_HEVC_REF_FRAMES],
            chroma_offset_l0: [[0; 2]; MAX_HEVC_REF_FRAMES],
            delta_luma_weight_l1: [0; MAX_HEVC_REF_FRAMES],
            luma_offset_l1: [0; MAX_HEVC_REF_FRAMES],
            delta_chroma_weight_l1: [[0; 2]; MAX_HEVC_REF_FRAMES],
            chroma_offset_l1: [[0; 2]; MAX_HEVC_REF_FRAMES],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcSliceHeader {
    pub nal_header: HevcNalHeader,
    pub first_slice_segment_in_pic_flag: bool,
    pub no_output_of_prior_pics_flag: bool,
    pub pps_id: u8,
    pub sps_id: u8,
    pub dependent_slice_segment_flag: bool,
    pub slice_segment_address: u32,
    pub slice_type: u8,
    pub pic_output_flag: bool,
    pub colour_plane_id: u8,
    pub slice_pic_order_cnt_lsb: u32,
    pub active_st_rps: ShortTermRps,
    pub st_rps_bits: u32,
    pub long_term_entries: Vec<HevcLongTermEntry>,
    pub slice_temporal_mvp_enabled_flag: bool,
    pub slice_sao_luma_flag: bool,
    pub slice_sao_chroma_flag: bool,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list_modification_flag_l0: bool,
    pub list_entry_l0: Vec<usize>,
    pub ref_pic_list_modification_flag_l1: bool,
    pub list_entry_l1: Vec<usize>,
    pub mvd_l1_zero_flag: bool,
    pub cabac_init_flag: bool,
    pub collocated_from_l0_flag: bool,
    pub collocated_ref_idx: u8,
    pub pred_weight: HevcPredWeightTable,
    pub five_minus_max_num_merge_cand: u8,
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub slice_deblocking_filter_disabled_flag: bool,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    pub slice_loop_filter_across_slices_enabled_flag: bool,
    pub num_entry_point_offsets: u16,
    pub entry_offset_to_subset_array: u16,
    /// Byte offset from start of NAL unit (including 2-byte NAL header) to `slice_data()` in RBSP.
    pub slice_data_byte_offset: u32,
    /// Number of `0x03` emulation prevention bytes inside the slice header.
    pub slice_data_num_emu_prevn_bytes: u16,
}

impl HevcSliceHeader {
    pub(crate) fn parse(
        nal: &[u8],
        sps_table: &[Option<HevcSps>; 16],
        pps_table: &[Option<HevcPps>; 64],
        prev_independent: Option<&Self>,
    ) -> Result<Self, CodecError> {
        let nal_header = HevcNalHeader::parse(nal)?;
        if !nal_header.is_vcl() {
            return Err(invalid("HEVC non-VCL NAL passed to slice header parser"));
        }
        if nal_header.nuh_layer_id != 0 {
            return Err(unsupported(format!(
                "HEVC non-base layer nuh_layer_id={} is unsupported",
                nal_header.nuh_layer_id
            )));
        }

        let (rbsp, epb_after) = strip_epb_with_counts(&nal[2..], MAX_SLICE_HEADER_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let first_slice_segment_in_pic_flag = br.read_flag()?;
        let no_output_of_prior_pics_flag = if nal_header.is_irap() {
            br.read_flag()?
        } else {
            false
        };

        let pps_id_u32 = br.read_ue()?;
        if pps_id_u32 > 63 {
            return Err(invalid("HEVC slice_pic_parameter_set_id out of range"));
        }
        let pps_id = pps_id_u32 as u8;
        let pps = pps_table[usize::from(pps_id)]
            .as_ref()
            .ok_or_else(|| invalid(format!("HEVC slice references missing PPS {pps_id}")))?;
        let sps = sps_table[usize::from(pps.sps_id)].as_ref().ok_or_else(|| {
            invalid(format!(
                "HEVC PPS {pps_id} references missing SPS {}",
                pps.sps_id
            ))
        })?;

        let mut dependent_slice_segment_flag = false;
        let mut slice_segment_address = 0_u32;
        if !first_slice_segment_in_pic_flag {
            if pps.dependent_slice_segments_enabled_flag {
                dependent_slice_segment_flag = br.read_flag()?;
            }
            let addr_bits = ceil_log2(sps.pic_size_in_ctbs_y());
            if addr_bits > 0 {
                slice_segment_address = br.read_bits(addr_bits)?;
            }
            if slice_segment_address >= sps.pic_size_in_ctbs_y() {
                return Err(invalid("HEVC slice_segment_address exceeds PicSizeInCtbsY"));
            }
        }

        let mut sh = if dependent_slice_segment_flag {
            let mut inherited = prev_independent
                .ok_or_else(|| {
                    invalid("HEVC dependent slice segment has no preceding independent slice")
                })?
                .clone();
            inherited.nal_header = nal_header;
            inherited.first_slice_segment_in_pic_flag = false;
            inherited.dependent_slice_segment_flag = true;
            inherited.slice_segment_address = slice_segment_address;
            inherited.num_entry_point_offsets = 0;
            inherited.entry_offset_to_subset_array = 0;
            inherited
        } else {
            // Skip reserved extra slice header bits.
            for _ in 0..pps.num_extra_slice_header_bits {
                let _ = br.read_bit()?;
            }

            let slice_type_u32 = br.read_ue()?;
            if slice_type_u32 > 2 {
                return Err(invalid(format!(
                    "HEVC slice_type {slice_type_u32} out of range 0..=2"
                )));
            }
            let slice_type = slice_type_u32 as u8;
            if nal_header.is_irap() && slice_type != HEVC_SLICE_I {
                return Err(invalid("HEVC IRAP slice must have slice_type == I"));
            }

            let pic_output_flag = if pps.output_flag_present_flag {
                br.read_flag()?
            } else {
                true
            };
            let colour_plane_id = if sps.separate_colour_plane_flag {
                br.read_bits(2)? as u8
            } else {
                0
            };

            let mut slice_pic_order_cnt_lsb = 0_u32;
            let mut active_st_rps = ShortTermRps::default();
            let mut st_rps_bits = 0_u32;
            let mut long_term_entries = Vec::new();
            let mut slice_temporal_mvp_enabled_flag = false;

            if !nal_header.is_idr() {
                let poc_bits = u32::from(sps.log2_max_pic_order_cnt_lsb_minus4) + 4;
                slice_pic_order_cnt_lsb = br.read_bits(poc_bits)?;

                let st_rps_sps_flag = br.read_flag()?;
                if !st_rps_sps_flag {
                    let start_bits = br.bits_consumed();
                    active_st_rps = parse_st_ref_pic_set(
                        &mut br,
                        sps.st_rps.len(),
                        sps.st_rps.len(),
                        &sps.st_rps,
                    )?;
                    st_rps_bits = (br.bits_consumed() - start_bits) as u32;
                } else {
                    if sps.st_rps.is_empty() {
                        return Err(invalid(
                            "short_term_ref_pic_set_sps_flag=1 but SPS defines 0 ST-RPS",
                        ));
                    }
                    let idx = if sps.st_rps.len() > 1 {
                        let bits = ceil_log2(sps.st_rps.len() as u32);
                        br.read_bits(bits)? as usize
                    } else {
                        0
                    };
                    active_st_rps = sps
                        .st_rps
                        .get(idx)
                        .ok_or_else(|| invalid("short_term_ref_pic_set_idx out of bounds"))?
                        .clone();
                }

                if sps.long_term_ref_pics_present_flag {
                    let num_lt_sps = if !sps.lt_ref_pic_poc_lsb_sps.is_empty() {
                        br.read_ue()? as usize
                    } else {
                        0
                    };
                    let num_lt_pics = br.read_ue()? as usize;
                    let total_lt = num_lt_sps.saturating_add(num_lt_pics);
                    if total_lt > MAX_HEVC_DPB_FRAMES {
                        return Err(invalid("HEVC long-term RPS entries exceed 16"));
                    }
                    long_term_entries.reserve(total_lt);
                    let mut prev_delta_msb_cycle = 0_u32;
                    let lt_idx_bits = ceil_log2(sps.lt_ref_pic_poc_lsb_sps.len() as u32);
                    for i in 0..total_lt {
                        let (poc_lsb_lt, used_by_curr_pic_lt) = if i < num_lt_sps {
                            let lt_idx = if lt_idx_bits > 0 {
                                br.read_bits(lt_idx_bits)? as usize
                            } else {
                                0
                            };
                            let &poc_lsb = sps
                                .lt_ref_pic_poc_lsb_sps
                                .get(lt_idx)
                                .ok_or_else(|| invalid("lt_idx_sps out of bounds"))?;
                            let used = sps.used_by_curr_pic_lt_sps_flag[lt_idx];
                            (poc_lsb, used)
                        } else {
                            let poc_lsb = br.read_bits(poc_bits)?;
                            let used = br.read_flag()?;
                            (poc_lsb, used)
                        };
                        let delta_poc_msb_present = br.read_flag()?;
                        // ITU-T H.265 Equation (7-52): when `delta_poc_msb_present_flag[i] == 0`,
                        // `delta_poc_msb_cycle_lt[i]` is inferred as 0, and `DeltaPocMsbCycleLt[i]`
                        // accumulates from `DeltaPocMsbCycleLt[i - 1]` except at `i == 0` and
                        // `i == num_long_term_sps`.
                        let cycle = if delta_poc_msb_present {
                            br.read_ue()?
                        } else {
                            0
                        };
                        let delta_poc_msb_cycle_lt = if i == 0 || i == num_lt_sps {
                            cycle
                        } else {
                            prev_delta_msb_cycle
                                .checked_add(cycle)
                                .ok_or_else(|| invalid("delta_poc_msb_cycle_lt overflow"))?
                        };
                        prev_delta_msb_cycle = delta_poc_msb_cycle_lt;
                        long_term_entries.push(HevcLongTermEntry {
                            poc_lsb_lt,
                            used_by_curr_pic_lt,
                            delta_poc_msb_present,
                            delta_poc_msb_cycle_lt,
                        });
                    }
                }

                if sps.sps_temporal_mvp_enabled_flag {
                    slice_temporal_mvp_enabled_flag = br.read_flag()?;
                }
            }

            let mut slice_sao_luma_flag = false;
            let mut slice_sao_chroma_flag = false;
            if sps.sample_adaptive_offset_enabled_flag {
                slice_sao_luma_flag = br.read_flag()?;
                if sps.chroma_array_type() != 0 {
                    slice_sao_chroma_flag = br.read_flag()?;
                }
            }

            let mut num_ref_idx_l0_active_minus1 = pps.num_ref_idx_l0_default_active_minus1;
            let mut num_ref_idx_l1_active_minus1 = pps.num_ref_idx_l1_default_active_minus1;
            let mut ref_pic_list_modification_flag_l0 = false;
            let mut list_entry_l0 = Vec::new();
            let mut ref_pic_list_modification_flag_l1 = false;
            let mut list_entry_l1 = Vec::new();
            let mut mvd_l1_zero_flag = false;
            let mut cabac_init_flag = false;
            let mut collocated_from_l0_flag = true;
            let collocated_ref_idx: u8;
            let mut pred_weight = HevcPredWeightTable::default();
            let mut five_minus_max_num_merge_cand = 0_u8;

            if slice_type == HEVC_SLICE_P || slice_type == HEVC_SLICE_B {
                let override_flag = br.read_flag()?;
                if override_flag {
                    let l0 = br.read_ue()?;
                    if l0 > 14 {
                        return Err(invalid("HEVC num_ref_idx_l0_active_minus1 exceeds 14"));
                    }
                    num_ref_idx_l0_active_minus1 = l0 as u8;
                    if slice_type == HEVC_SLICE_B {
                        let l1 = br.read_ue()?;
                        if l1 > 14 {
                            return Err(invalid("HEVC num_ref_idx_l1_active_minus1 exceeds 14"));
                        }
                        num_ref_idx_l1_active_minus1 = l1 as u8;
                    }
                }

                let num_poc_total_curr = active_st_rps.num_used_by_curr()
                    + long_term_entries
                        .iter()
                        .filter(|e| e.used_by_curr_pic_lt)
                        .count();

                if pps.lists_modification_present_flag && num_poc_total_curr > 1 {
                    let entry_bits = ceil_log2(num_poc_total_curr as u32);
                    ref_pic_list_modification_flag_l0 = br.read_flag()?;
                    if ref_pic_list_modification_flag_l0 {
                        let len = usize::from(num_ref_idx_l0_active_minus1) + 1;
                        list_entry_l0.reserve(len);
                        for _ in 0..len {
                            let idx = br.read_bits(entry_bits)? as usize;
                            if idx >= num_poc_total_curr {
                                return Err(invalid("HEVC list_entry_l0 out of bounds"));
                            }
                            list_entry_l0.push(idx);
                        }
                    }
                    if slice_type == HEVC_SLICE_B {
                        ref_pic_list_modification_flag_l1 = br.read_flag()?;
                        if ref_pic_list_modification_flag_l1 {
                            let len = usize::from(num_ref_idx_l1_active_minus1) + 1;
                            list_entry_l1.reserve(len);
                            for _ in 0..len {
                                let idx = br.read_bits(entry_bits)? as usize;
                                if idx >= num_poc_total_curr {
                                    return Err(invalid("HEVC list_entry_l1 out of bounds"));
                                }
                                list_entry_l1.push(idx);
                            }
                        }
                    }
                }

                if slice_type == HEVC_SLICE_B {
                    mvd_l1_zero_flag = br.read_flag()?;
                }
                if pps.cabac_init_present_flag {
                    cabac_init_flag = br.read_flag()?;
                }
                if slice_temporal_mvp_enabled_flag {
                    if slice_type == HEVC_SLICE_B {
                        collocated_from_l0_flag = br.read_flag()?;
                    }
                    let need_col_idx = (collocated_from_l0_flag
                        && num_ref_idx_l0_active_minus1 > 0)
                        || (!collocated_from_l0_flag && num_ref_idx_l1_active_minus1 > 0);
                    if need_col_idx {
                        let col = br.read_ue()?;
                        let max_col = if collocated_from_l0_flag {
                            u32::from(num_ref_idx_l0_active_minus1)
                        } else {
                            u32::from(num_ref_idx_l1_active_minus1)
                        };
                        if col > max_col {
                            return Err(invalid("HEVC collocated_ref_idx exceeds active ref list"));
                        }
                        collocated_ref_idx = col as u8;
                    } else {
                        collocated_ref_idx = 0;
                    }
                } else {
                    collocated_ref_idx = 0xFF;
                }

                if (pps.weighted_pred_flag && slice_type == HEVC_SLICE_P)
                    || (pps.weighted_bipred_flag && slice_type == HEVC_SLICE_B)
                {
                    pred_weight = parse_pred_weight_table(
                        &mut br,
                        sps.chroma_array_type(),
                        slice_type,
                        num_ref_idx_l0_active_minus1,
                        num_ref_idx_l1_active_minus1,
                    )?;
                }

                let five_minus = br.read_ue()?;
                if five_minus > 4 {
                    return Err(invalid("HEVC five_minus_max_num_merge_cand exceeds 4"));
                }
                five_minus_max_num_merge_cand = five_minus as u8;
            } else {
                // I-slice: VA-API convention sets collocated_ref_idx = 0xFF when unused.
                collocated_ref_idx = 0xFF;
            }

            let slice_qp_delta_i32 = br.read_se()?;
            let slice_qp_delta = i8::try_from(slice_qp_delta_i32)
                .map_err(|_| invalid("HEVC slice_qp_delta out of i8 range"))?;

            let mut slice_cb_qp_offset = 0_i8;
            let mut slice_cr_qp_offset = 0_i8;
            if pps.pps_slice_chroma_qp_offsets_present_flag {
                let cb = br.read_se()?;
                let cr = br.read_se()?;
                if !(-12..=12).contains(&cb) || !(-12..=12).contains(&cr) {
                    return Err(invalid("HEVC slice_cb/cr_qp_offset out of range [-12, 12]"));
                }
                slice_cb_qp_offset = cb as i8;
                slice_cr_qp_offset = cr as i8;
            }

            let mut slice_deblocking_filter_disabled_flag = pps.pps_deblocking_filter_disabled_flag;
            let mut slice_beta_offset_div2 = pps.pps_beta_offset_div2;
            let mut slice_tc_offset_div2 = pps.pps_tc_offset_div2;
            if pps.deblocking_filter_override_enabled_flag && br.read_flag()? {
                slice_deblocking_filter_disabled_flag = br.read_flag()?;
                if !slice_deblocking_filter_disabled_flag {
                    let beta = br.read_se()?;
                    let tc = br.read_se()?;
                    if !(-6..=6).contains(&beta) || !(-6..=6).contains(&tc) {
                        return Err(invalid(
                            "HEVC slice_beta/tc_offset_div2 out of range [-6, 6]",
                        ));
                    }
                    slice_beta_offset_div2 = beta as i8;
                    slice_tc_offset_div2 = tc as i8;
                }
            }

            let slice_loop_filter_across_slices_enabled_flag = if pps
                .pps_loop_filter_across_slices_enabled_flag
                && (slice_sao_luma_flag
                    || slice_sao_chroma_flag
                    || !slice_deblocking_filter_disabled_flag)
            {
                br.read_flag()?
            } else {
                pps.pps_loop_filter_across_slices_enabled_flag
            };

            Self {
                nal_header,
                first_slice_segment_in_pic_flag,
                no_output_of_prior_pics_flag,
                pps_id,
                sps_id: pps.sps_id,
                dependent_slice_segment_flag: false,
                slice_segment_address,
                slice_type,
                pic_output_flag,
                colour_plane_id,
                slice_pic_order_cnt_lsb,
                active_st_rps,
                st_rps_bits,
                long_term_entries,
                slice_temporal_mvp_enabled_flag,
                slice_sao_luma_flag,
                slice_sao_chroma_flag,
                num_ref_idx_l0_active_minus1,
                num_ref_idx_l1_active_minus1,
                ref_pic_list_modification_flag_l0,
                list_entry_l0,
                ref_pic_list_modification_flag_l1,
                list_entry_l1,
                mvd_l1_zero_flag,
                cabac_init_flag,
                collocated_from_l0_flag,
                collocated_ref_idx,
                pred_weight,
                five_minus_max_num_merge_cand,
                slice_qp_delta,
                slice_cb_qp_offset,
                slice_cr_qp_offset,
                slice_deblocking_filter_disabled_flag,
                slice_beta_offset_div2,
                slice_tc_offset_div2,
                slice_loop_filter_across_slices_enabled_flag,
                num_entry_point_offsets: 0,
                entry_offset_to_subset_array: 0,
                slice_data_byte_offset: 0,
                slice_data_num_emu_prevn_bytes: 0,
            }
        };

        if pps.tiles_enabled_flag || pps.entropy_coding_sync_enabled_flag {
            let num_ep = br.read_ue()?;
            if num_ep > MAX_ENTRY_POINT_OFFSETS {
                return Err(invalid("HEVC num_entry_point_offsets exceeds safety bound"));
            }
            sh.num_entry_point_offsets = num_ep as u16;
            if num_ep > 0 {
                let offset_len_minus1 = br.read_ue()?;
                if offset_len_minus1 > 31 {
                    return Err(invalid("HEVC offset_len_minus1 exceeds 31"));
                }
                let bits_per_entry = offset_len_minus1 + 1;
                for _ in 0..num_ep {
                    let _ = br.read_bits(bits_per_entry)?;
                }
            }
        }

        if pps.slice_segment_header_extension_present_flag {
            let ext_len = br.read_ue()?;
            if ext_len > MAX_SLICE_EXT_BYTES {
                return Err(invalid(
                    "HEVC slice_segment_header_extension_length exceeds safety bound",
                ));
            }
            for _ in 0..ext_len {
                let _ = br.read_bits(8)?;
            }
        }

        // `byte_alignment()` (ITU-T H.265 7.3.6.1): `alignment_bit_equal_to_one` then zero bits.
        let align_one = br.read_bit()?;
        if align_one != 1 {
            return Err(invalid("HEVC slice header alignment_bit_equal_to_one is 0"));
        }
        while !br.bits_consumed().is_multiple_of(8) {
            let zero = br.read_bit()?;
            if zero != 0 {
                return Err(invalid(
                    "HEVC slice header alignment_bit_equal_to_zero is 1",
                ));
            }
        }

        let header_rbsp_bytes = br.bits_consumed() / 8;
        let emu_prev_bytes = if header_rbsp_bytes == 0 {
            0
        } else {
            epb_after
                .get(header_rbsp_bytes - 1)
                .copied()
                .ok_or_else(|| invalid("HEVC slice header exceeds RBSP length"))?
        };
        let byte_offset = 2_usize
            .checked_add(header_rbsp_bytes)
            .ok_or_else(|| invalid("HEVC slice_data_byte_offset overflow"))?;
        let raw_header_end = byte_offset
            .checked_add(usize::from(emu_prev_bytes))
            .ok_or_else(|| invalid("HEVC raw slice header length overflow"))?;
        if raw_header_end > nal.len() {
            return Err(invalid("HEVC slice header extends past NAL unit end"));
        }

        sh.slice_data_byte_offset = u32::try_from(byte_offset)
            .map_err(|_| invalid("HEVC slice_data_byte_offset overflows u32"))?;
        sh.slice_data_num_emu_prevn_bytes = emu_prev_bytes;

        Ok(sh)
    }

    pub(crate) fn num_ref_idx_l0_active(&self) -> usize {
        if self.slice_type == HEVC_SLICE_I {
            0
        } else {
            usize::from(self.num_ref_idx_l0_active_minus1) + 1
        }
    }

    pub(crate) fn num_ref_idx_l1_active(&self) -> usize {
        if self.slice_type == HEVC_SLICE_B {
            usize::from(self.num_ref_idx_l1_active_minus1) + 1
        } else {
            0
        }
    }
}

fn parse_pred_weight_table(
    br: &mut RbspReader<'_>,
    chroma_array_type: u8,
    slice_type: u8,
    num_ref_idx_l0_minus1: u8,
    num_ref_idx_l1_minus1: u8,
) -> Result<HevcPredWeightTable, CodecError> {
    let mut t = HevcPredWeightTable::default();
    let luma_denom = br.read_ue()?;
    if luma_denom > 7 {
        return Err(invalid("HEVC luma_log2_weight_denom exceeds 7"));
    }
    t.luma_log2_weight_denom = luma_denom as u8;
    let mut chroma_denom = luma_denom as i32;
    if chroma_array_type != 0 {
        let delta = br.read_se()?;
        chroma_denom = chroma_denom
            .checked_add(delta)
            .ok_or_else(|| invalid("HEVC chroma_log2_weight_denom overflow"))?;
        if !(0..=7).contains(&chroma_denom) {
            return Err(invalid("HEVC chroma_log2_weight_denom out of range 0..=7"));
        }
        t.delta_chroma_log2_weight_denom = delta as i8;
    }

    parse_pred_weight_list(
        br,
        chroma_array_type,
        chroma_denom as u32,
        usize::from(num_ref_idx_l0_minus1) + 1,
        &mut t.delta_luma_weight_l0,
        &mut t.luma_offset_l0,
        &mut t.delta_chroma_weight_l0,
        &mut t.chroma_offset_l0,
    )?;

    if slice_type == HEVC_SLICE_B {
        parse_pred_weight_list(
            br,
            chroma_array_type,
            chroma_denom as u32,
            usize::from(num_ref_idx_l1_minus1) + 1,
            &mut t.delta_luma_weight_l1,
            &mut t.luma_offset_l1,
            &mut t.delta_chroma_weight_l1,
            &mut t.chroma_offset_l1,
        )?;
    }
    Ok(t)
}

#[allow(clippy::too_many_arguments)]
fn parse_pred_weight_list(
    br: &mut RbspReader<'_>,
    chroma_array_type: u8,
    chroma_denom: u32,
    count: usize,
    delta_luma_weight: &mut [i8; MAX_HEVC_REF_FRAMES],
    luma_offset: &mut [i8; MAX_HEVC_REF_FRAMES],
    delta_chroma_weight: &mut [[i8; 2]; MAX_HEVC_REF_FRAMES],
    chroma_offset: &mut [[i8; 2]; MAX_HEVC_REF_FRAMES],
) -> Result<(), CodecError> {
    let mut luma_flags = [false; MAX_HEVC_REF_FRAMES];
    let mut chroma_flags = [false; MAX_HEVC_REF_FRAMES];
    for flag in luma_flags.iter_mut().take(count) {
        *flag = br.read_flag()?;
    }
    if chroma_array_type != 0 {
        for flag in chroma_flags.iter_mut().take(count) {
            *flag = br.read_flag()?;
        }
    }
    for i in 0..count {
        if luma_flags[i] {
            let dw = br.read_se()?;
            let off = br.read_se()?;
            if !(-128..=127).contains(&dw) || !(-128..=127).contains(&off) {
                return Err(invalid("HEVC luma weight/offset out of [-128, 127]"));
            }
            delta_luma_weight[i] = dw as i8;
            luma_offset[i] = off as i8;
        }
        if chroma_flags[i] {
            for j in 0..2 {
                let dw = br.read_se()?;
                let doff = br.read_se()?;
                if !(-128..=127).contains(&dw) || !(-512..=511).contains(&doff) {
                    return Err(invalid("HEVC chroma weight/offset out of spec range"));
                }
                delta_chroma_weight[i][j] = dw as i8;
                // ITU-T H.265 Equation (7-56) for 8-bit (`WpOffsetHalfRangeC = 128`).
                let weight = (1_i32 << chroma_denom) + dw;
                let off = (128_i32 + doff - ((128_i32 * weight) >> chroma_denom)).clamp(-128, 127);
                chroma_offset[i][j] = off as i8;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// HEVC DPB, POC, RPS, and Reference Picture Lists (ITU-T H.265 8.3.1, 8.3.2, 8.3.4)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HevcRpsRole {
    Unused,
    StCurrBefore,
    StCurrAfter,
    LtCurr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HevcDpbPic {
    pub surface_slot: usize,
    pub poc: i32,
    pub pts: i64,
    pub is_reference: bool,
    pub is_long_term: bool,
    pub needs_output: bool,
    pub rps_role: HevcRpsRole,
}

/// Resolved VA-API reference tables for one picture + slice.
#[derive(Debug, Clone)]
pub(crate) struct HevcRefState {
    /// Active reference pictures mapped into `VAPictureParameterBufferHEVC::ReferenceFrames[0..15]`.
    pub ref_frames: Vec<HevcDpbPic>,
    /// Indices into `ref_frames` for the three active RPS sets used by `build_ref_lists`.
    pub st_curr_before: Vec<u8>,
    pub st_curr_after: Vec<u8>,
    pub lt_curr: Vec<u8>,
}

impl HevcRefState {
    /// Builds VA-API `RefPicList[0]` and `RefPicList[1]` (indices `0..15` into `ref_frames`,
    /// `0xFF` for unused entries) per ITU-T H.265 8.3.4.
    pub(crate) fn build_ref_lists(&self, sh: &HevcSliceHeader) -> [[u8; MAX_HEVC_REF_FRAMES]; 2] {
        let mut out = [[0xFF_u8; MAX_HEVC_REF_FRAMES]; 2];
        if sh.slice_type == HEVC_SLICE_I {
            return out;
        }
        let num_poc_total_curr =
            self.st_curr_before.len() + self.st_curr_after.len() + self.lt_curr.len();
        if num_poc_total_curr == 0 {
            return out;
        }

        // L0: [StCurrBefore, StCurrAfter, LtCurr]
        let l0_len = sh.num_ref_idx_l0_active().min(MAX_HEVC_REF_FRAMES);
        let mut temp0 = Vec::with_capacity(l0_len.max(num_poc_total_curr));
        while temp0.len() < l0_len {
            temp0.extend_from_slice(&self.st_curr_before);
            temp0.extend_from_slice(&self.st_curr_after);
            temp0.extend_from_slice(&self.lt_curr);
        }
        for (i, slot) in out[0].iter_mut().enumerate().take(l0_len) {
            *slot = if sh.ref_pic_list_modification_flag_l0 {
                sh.list_entry_l0
                    .get(i)
                    .and_then(|&idx| temp0.get(idx).copied())
                    .unwrap_or(0xFF)
            } else {
                temp0.get(i).copied().unwrap_or(0xFF)
            };
        }

        // L1 (B slices only): [StCurrAfter, StCurrBefore, LtCurr]
        if sh.slice_type == HEVC_SLICE_B {
            let l1_len = sh.num_ref_idx_l1_active().min(MAX_HEVC_REF_FRAMES);
            let mut temp1 = Vec::with_capacity(l1_len.max(num_poc_total_curr));
            while temp1.len() < l1_len {
                temp1.extend_from_slice(&self.st_curr_after);
                temp1.extend_from_slice(&self.st_curr_before);
                temp1.extend_from_slice(&self.lt_curr);
            }
            for (i, slot) in out[1].iter_mut().enumerate().take(l1_len) {
                *slot = if sh.ref_pic_list_modification_flag_l1 {
                    sh.list_entry_l1
                        .get(i)
                        .and_then(|&idx| temp1.get(idx).copied())
                        .unwrap_or(0xFF)
                } else {
                    temp1.get(i).copied().unwrap_or(0xFF)
                };
            }
        }
        out
    }
}

#[derive(Debug)]
pub(crate) struct HevcDpb {
    pics: Vec<HevcDpbPic>,
    prev_tid0_poc_msb: i32,
    prev_tid0_poc_lsb: i32,
    has_prev_tid0: bool,
    /// True before the first decoded picture, after `reset()` / `flush()`, or after an EOS (NAL
    /// 36) / EOB (NAL 37) boundary. Per ITU-T H.265 8.1.3, a CRA picture decoded in this state
    /// receives `NoRaslOutputFlag = 1`; mid-stream CRAs receive `NoRaslOutputFlag = 0`.
    first_pic_after_eos_or_reset: bool,
    /// `NoRaslOutputFlag` of the most recently decoded (associated) IRAP picture (ITU-T H.265
    /// 8.1.3). When `true`, associated RASL pictures are skipped rather than decoded with missing
    /// references, and an IRAP picture in that state resets `PicOrderCntMsb = 0` and clears the
    /// DPB reference set.
    associated_irap_no_rasl_output: bool,
}

impl Default for HevcDpb {
    fn default() -> Self {
        Self {
            pics: Vec::new(),
            prev_tid0_poc_msb: 0,
            prev_tid0_poc_lsb: 0,
            has_prev_tid0: false,
            first_pic_after_eos_or_reset: true,
            associated_irap_no_rasl_output: true,
        }
    }
}

impl HevcDpb {
    pub(crate) fn reset(&mut self) {
        self.pics.clear();
        self.prev_tid0_poc_msb = 0;
        self.prev_tid0_poc_lsb = 0;
        self.has_prev_tid0 = false;
        self.first_pic_after_eos_or_reset = true;
        self.associated_irap_no_rasl_output = true;
    }

    /// Records an End-of-Sequence (NAL 36) or End-of-Bitstream (NAL 37) boundary so the next IRAP
    /// picture receives `NoRaslOutputFlag = 1` per ITU-T H.265 8.1.3.
    pub(crate) fn mark_eos(&mut self) {
        self.first_pic_after_eos_or_reset = true;
    }

    /// Returns `true` when this picture must be skipped (not decoded or output): specifically, a
    /// RASL picture whose associated IRAP picture had `NoRaslOutputFlag == 1` (ITU-T H.265 8.1.3).
    pub(crate) fn should_skip_picture(&self, sh: &HevcSliceHeader) -> bool {
        sh.nal_header.is_rasl() && self.associated_irap_no_rasl_output
    }

    pub(crate) fn is_slot_in_use(&self, slot: usize) -> bool {
        self.pics.iter().any(|p| p.surface_slot == slot)
    }

    /// Computes Picture Order Count (`PicOrderCntVal`) per ITU-T H.265 8.1.3 and 8.3.1.
    pub(crate) fn compute_poc(&mut self, sps: &HevcSps, sh: &HevcSliceHeader) -> i32 {
        let hdr = sh.nal_header;
        // ITU-T H.265 8.1.3: IDR and BLA always have `NoRaslOutputFlag = 1`; CRA has
        // `NoRaslOutputFlag = 1` only as the first picture, after EOS/EOB, or after flush/reset.
        let no_rasl_output = if hdr.is_irap() {
            let flag = hdr.is_idr() || hdr.is_bla() || self.first_pic_after_eos_or_reset;
            self.associated_irap_no_rasl_output = flag;
            flag
        } else {
            false
        };
        self.first_pic_after_eos_or_reset = false;

        let max_poc_lsb = sps.max_poc_lsb();
        let half_poc_lsb = max_poc_lsb / 2;
        // For IDR, `slice_pic_order_cnt_lsb` is not coded and inferred as 0.
        // For BLA and CRA, `slice_pic_order_cnt_lsb` IS coded and preserved in `PicOrderCntVal`.
        let poc_lsb = if hdr.is_idr() {
            0
        } else {
            sh.slice_pic_order_cnt_lsb as i32
        };

        // ITU-T H.265 8.3.1: `PicOrderCntMsb = 0` only for IRAP pictures with
        // `NoRaslOutputFlag == 1` (or when no prior `prevTid0Pic` exists). Mid-stream CRAs
        // (`NoRaslOutputFlag == 0`) use normal MSB derivation so POC continues past `MaxPicOrderCntLsb`.
        let poc_msb = if (hdr.is_irap() && no_rasl_output) || !self.has_prev_tid0 {
            0
        } else if poc_lsb < self.prev_tid0_poc_lsb
            && (self.prev_tid0_poc_lsb - poc_lsb) >= half_poc_lsb
        {
            self.prev_tid0_poc_msb.wrapping_add(max_poc_lsb)
        } else if poc_lsb > self.prev_tid0_poc_lsb
            && (poc_lsb - self.prev_tid0_poc_lsb) > half_poc_lsb
        {
            self.prev_tid0_poc_msb.wrapping_sub(max_poc_lsb)
        } else {
            self.prev_tid0_poc_msb
        };

        let poc = poc_msb.wrapping_add(poc_lsb);

        if (hdr.is_irap() && no_rasl_output)
            || (hdr.temporal_id() == 0
                && !hdr.is_rasl()
                && !hdr.is_radl()
                && !hdr.is_sublayer_non_ref())
        {
            self.prev_tid0_poc_msb = poc_msb;
            self.prev_tid0_poc_lsb = poc_lsb;
            self.has_prev_tid0 = true;
        }
        poc
    }

    /// Applies the current picture's RPS (ITU-T H.265 8.3.2), updating DPB reference markings,
    /// draining any prior output pictures if an IRAP with `NoRaslOutputFlag == 1` resets the CVS,
    /// and returning `(drained_prior_output, ref_state)` ready for VA-API buffer construction.
    pub(crate) fn prepare_picture(
        &mut self,
        sps: &HevcSps,
        sh: &HevcSliceHeader,
        curr_poc: i32,
    ) -> (Vec<HevcDpbPic>, HevcRefState) {
        let mut drained = Vec::new();
        // ITU-T H.265 8.3.2 / C.5.2.2: Any IRAP picture with `NoRaslOutputFlag == 1` (IDR, BLA,
        // or CRA as first picture / after EOS / after flush) empties the reference set and resets
        // the DPB (draining prior output pictures unless `no_output_of_prior_pics_flag` is set).
        // A mid-stream CRA (`NoRaslOutputFlag == 0`) keeps prior DPB pictures for output and RASL
        // references via its signalled RPS.
        if sh.nal_header.is_irap()
            && (sh.nal_header.is_idr()
                || sh.nal_header.is_bla()
                || self.associated_irap_no_rasl_output)
        {
            if !sh.no_output_of_prior_pics_flag {
                drained = self.drain_all_output();
            }
            self.pics.clear();
            return (
                drained,
                HevcRefState {
                    ref_frames: Vec::new(),
                    st_curr_before: Vec::new(),
                    st_curr_after: Vec::new(),
                    lt_curr: Vec::new(),
                },
            );
        }

        // Compute target POCs for the 5 RPS sets.
        let mut poc_st_curr_before = Vec::new();
        let mut poc_st_curr_after = Vec::new();
        let mut poc_st_foll = Vec::new();
        for (&delta, &used) in sh
            .active_st_rps
            .delta_poc_s0
            .iter()
            .zip(sh.active_st_rps.used_s0.iter())
        {
            let target = curr_poc.wrapping_add(delta);
            if used {
                poc_st_curr_before.push(target);
            } else {
                poc_st_foll.push(target);
            }
        }
        for (&delta, &used) in sh
            .active_st_rps
            .delta_poc_s1
            .iter()
            .zip(sh.active_st_rps.used_s1.iter())
        {
            let target = curr_poc.wrapping_add(delta);
            if used {
                poc_st_curr_after.push(target);
            } else {
                poc_st_foll.push(target);
            }
        }

        let max_poc_lsb = sps.max_poc_lsb();
        let mut lt_curr_targets: Vec<(i32, bool)> = Vec::new();
        let mut lt_foll_targets: Vec<(i32, bool)> = Vec::new();
        for lt in &sh.long_term_entries {
            let poc_lt = if lt.delta_poc_msb_present {
                let msb_base = curr_poc.wrapping_sub(curr_poc.rem_euclid(max_poc_lsb));
                let target = msb_base
                    .wrapping_sub((lt.delta_poc_msb_cycle_lt as i32).wrapping_mul(max_poc_lsb))
                    .wrapping_add(lt.poc_lsb_lt as i32);
                (target, true)
            } else {
                (lt.poc_lsb_lt as i32, false)
            };
            if lt.used_by_curr_pic_lt {
                lt_curr_targets.push(poc_lt);
            } else {
                lt_foll_targets.push(poc_lt);
            }
        }

        // Reset roles and reference status on all DPB entries; re-mark those referenced by RPS.
        for pic in &mut self.pics {
            pic.is_reference = false;
            pic.is_long_term = false;
            pic.rps_role = HevcRpsRole::Unused;
        }

        let mut ref_frames: Vec<HevcDpbPic> = Vec::new();
        let mut push_ref = |pic: &HevcDpbPic| -> Option<u8> {
            if let Some(pos) = ref_frames
                .iter()
                .position(|r| r.surface_slot == pic.surface_slot)
            {
                return Some(pos as u8);
            }
            if ref_frames.len() >= MAX_HEVC_REF_FRAMES {
                return None;
            }
            let idx = ref_frames.len() as u8;
            ref_frames.push(pic.clone());
            Some(idx)
        };

        let matches_lt = |pic: &HevcDpbPic, target: i32, full_poc: bool| -> bool {
            if full_poc {
                pic.poc == target
            } else {
                pic.poc.rem_euclid(max_poc_lsb) == target
            }
        };

        // ITU-T H.265 8.3.2: Derive long-term RPS sets first, then short-term sets from remaining
        // unclaimed DPB pictures so a picture is never claimed by both LT and ST sets.
        let mut lt_curr = Vec::new();
        for &(target, full) in &lt_curr_targets {
            if let Some(pic) = self
                .pics
                .iter_mut()
                .find(|p| !p.is_reference && matches_lt(p, target, full))
            {
                pic.is_reference = true;
                pic.is_long_term = true;
                pic.rps_role = HevcRpsRole::LtCurr;
                if let Some(idx) = push_ref(pic) {
                    lt_curr.push(idx);
                }
            }
        }

        for &(target, full) in &lt_foll_targets {
            if let Some(pic) = self
                .pics
                .iter_mut()
                .find(|p| !p.is_reference && matches_lt(p, target, full))
            {
                pic.is_reference = true;
                pic.is_long_term = true;
                let _ = push_ref(pic);
            }
        }

        let mut st_curr_before = Vec::new();
        for &target in &poc_st_curr_before {
            if let Some(pic) = self
                .pics
                .iter_mut()
                .find(|p| !p.is_reference && p.poc == target)
            {
                pic.is_reference = true;
                pic.is_long_term = false;
                pic.rps_role = HevcRpsRole::StCurrBefore;
                if let Some(idx) = push_ref(pic) {
                    st_curr_before.push(idx);
                }
            }
        }

        let mut st_curr_after = Vec::new();
        for &target in &poc_st_curr_after {
            if let Some(pic) = self
                .pics
                .iter_mut()
                .find(|p| !p.is_reference && p.poc == target)
            {
                pic.is_reference = true;
                pic.is_long_term = false;
                pic.rps_role = HevcRpsRole::StCurrAfter;
                if let Some(idx) = push_ref(pic) {
                    st_curr_after.push(idx);
                }
            }
        }

        for &target in &poc_st_foll {
            if let Some(pic) = self
                .pics
                .iter_mut()
                .find(|p| !p.is_reference && p.poc == target)
            {
                pic.is_reference = true;
                pic.is_long_term = false;
                let _ = push_ref(pic);
            }
        }

        // Evict entries that are neither needed for reference nor pending output.
        self.pics.retain(|p| p.is_reference || p.needs_output);

        (
            drained,
            HevcRefState {
                ref_frames,
                st_curr_before,
                st_curr_after,
                lt_curr,
            },
        )
    }

    /// Inserts the newly decoded picture into the DPB and bumps any pictures ready for display
    /// order output per ITU-T H.265 C.5.2.2.
    pub(crate) fn commit_picture(&mut self, sps: &HevcSps, mut pic: HevcDpbPic) -> Vec<HevcDpbPic> {
        pic.is_reference = true;
        self.pics.push(pic);

        let reorder_depth = sps.reorder_depth();
        let max_dpb = sps.dpb_size().min(MAX_HEVC_DPB_FRAMES);
        let mut out = Vec::new();

        loop {
            let pending_output = self.pics.iter().filter(|p| p.needs_output).count();
            if pending_output == 0 {
                break;
            }
            if pending_output <= reorder_depth && self.pics.len() <= max_dpb {
                break;
            }
            let Some((best_idx, _)) = self
                .pics
                .iter()
                .enumerate()
                .filter(|(_, p)| p.needs_output)
                .min_by_key(|(_, p)| p.poc)
            else {
                break;
            };
            self.pics[best_idx].needs_output = false;
            out.push(self.pics[best_idx].clone());
            self.pics.retain(|p| p.is_reference || p.needs_output);
        }

        out
    }

    /// Drains all remaining output-pending pictures in ascending POC order.
    pub(crate) fn drain_all_output(&mut self) -> Vec<HevcDpbPic> {
        let mut ready: Vec<HevcDpbPic> = self
            .pics
            .iter_mut()
            .filter(|p| p.needs_output)
            .map(|p| {
                p.needs_output = false;
                p.clone()
            })
            .collect();
        ready.sort_by_key(|p| p.poc);
        self.pics.retain(|p| p.is_reference || p.needs_output);
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("codec")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                used: 0,
            }
        }
        fn push_bit(&mut self, bit: u8) {
            self.cur = (self.cur << 1) | (bit & 1);
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }
        fn push_bits(&mut self, val: u32, count: u8) {
            for shift in (0..count).rev() {
                self.push_bit(((val >> shift) & 1) as u8);
            }
        }
        fn push_ue(&mut self, val: u32) {
            let code_num = u64::from(val) + 1;
            let bits = (64 - code_num.leading_zeros()) as u8;
            for _ in 0..(bits - 1) {
                self.push_bit(0);
            }
            for shift in (0..bits).rev() {
                self.push_bit(((code_num >> shift) & 1) as u8);
            }
        }
        fn push_se(&mut self, val: i32) {
            let code_num = if val <= 0 {
                (-2_i64 * i64::from(val)) as u32
            } else {
                (2_i64 * i64::from(val) - 1) as u32
            };
            self.push_ue(code_num);
        }
        fn into_nal(mut self, nal_type: u8) -> Vec<u8> {
            self.push_bit(1);
            while self.used != 0 {
                self.push_bit(0);
            }
            let mut nal = Vec::with_capacity(self.bytes.len() + 8);
            nal.push(nal_type << 1);
            nal.push(0x01); // nuh_layer_id = 0, nuh_temporal_id_plus1 = 1
            let mut zeros = 0_u8;
            for b in self.bytes {
                if zeros == 2 && b <= 3 {
                    nal.push(3);
                    zeros = 0;
                }
                nal.push(b);
                zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
            }
            nal
        }
    }

    fn build_synthetic_sps(chroma_format_idc: u32, bit_depth_minus8: u32, crop_r: u32) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.push_bits(0, 4); // vps_id
        w.push_bits(0, 3); // max_sub_layers_minus1
        w.push_bit(1); // temporal_id_nesting_flag
        // profile_tier_level(true, 0): 96 bits
        w.push_bits(0, 2); // profile_space
        w.push_bit(0); // tier
        w.push_bits(if bit_depth_minus8 > 0 { 2 } else { 1 }, 5); // Main or Main10
        w.push_bits(0, 32); // compat flags
        w.push_bits(0, 24); // constraint hi
        w.push_bits(0, 24); // constraint lo
        w.push_bits(93, 8); // level 3.1
        w.push_ue(0); // sps_id
        w.push_ue(chroma_format_idc);
        if chroma_format_idc == 3 {
            w.push_bit(0); // separate_colour_plane_flag
        }
        w.push_ue(256); // pic_width_in_luma_samples
        w.push_ue(256); // pic_height_in_luma_samples
        if crop_r > 0 {
            w.push_bit(1); // conformance_window_flag
            w.push_ue(0); // left
            w.push_ue(crop_r); // right
            w.push_ue(0); // top
            w.push_ue(0); // bottom
        } else {
            w.push_bit(0);
        }
        w.push_ue(bit_depth_minus8); // luma
        w.push_ue(bit_depth_minus8); // chroma
        w.push_ue(4); // log2_max_pic_order_cnt_lsb_minus4
        w.push_bit(0); // sub_layer_ordering_info_present
        w.push_ue(2); // max_dec_pic_buffering_minus1
        w.push_ue(0); // max_num_reorder_pics
        w.push_ue(0); // max_latency_increase_plus1
        w.push_ue(0); // log2_min_luma_coding_block_size_minus3 (8)
        w.push_ue(3); // log2_diff_max_min_luma_coding_block_size (64)
        w.push_ue(0); // log2_min_luma_transform_block_size_minus2 (4)
        w.push_ue(3); // log2_diff_max_min_luma_transform_block_size (32)
        w.push_ue(0); // max_transform_hierarchy_depth_inter
        w.push_ue(0); // max_transform_hierarchy_depth_intra
        w.push_bit(0); // scaling_list_enabled_flag
        w.push_bit(0); // amp_enabled_flag
        w.push_bit(1); // sao_enabled_flag
        w.push_bit(0); // pcm_enabled_flag
        w.push_ue(0); // num_short_term_ref_pic_sets
        w.push_bit(0); // long_term_ref_pics_present_flag
        w.push_bit(1); // sps_temporal_mvp_enabled_flag
        w.push_bit(1); // strong_intra_smoothing_enabled_flag
        w.push_bit(0); // vui_parameters_present_flag
        w.push_bit(0); // sps_extension_present_flag
        w.into_nal(NAL_SPS)
    }

    #[test]
    fn parses_wp_f1_hevc_fixture_vps_sps_pps_and_slices() {
        let data = fixture("pattern_256x256_4f.h265");
        let nals = split_annexb_nals(&data).expect("split Annex B");
        assert_eq!(nals.len(), 7, "expected VPS + SPS + PPS + 4 VCL NALs");

        let vps = HevcVps::parse(nals[0]).expect("parse VPS");
        assert_eq!(vps.vps_id, 0);

        let sps = HevcSps::parse(nals[1]).expect("parse SPS");
        assert_eq!(sps.sps_id, 0);
        assert_eq!(sps.pic_width_in_luma_samples, 256);
        assert_eq!(sps.pic_height_in_luma_samples, 256);
        assert_eq!((sps.coded_width(), sps.coded_height()), (256, 256));
        assert_eq!((sps.display_width, sps.display_height), (256, 256));
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.bit_depth_luma_minus8, 0);
        assert_eq!(sps.bit_depth_chroma_minus8, 0);
        sps.check_vaapi_main_8bit().expect("8-bit 4:2:0 Main");

        let pps = HevcPps::parse(nals[2]).expect("parse PPS");
        assert_eq!(pps.pps_id, 0);
        assert_eq!(pps.sps_id, 0);
        assert_eq!(pps.effective_scaling_lists(&sps).list_4x4[0], [16_u8; 16]);

        let mut sps_table: [Option<HevcSps>; 16] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<HevcPps>; 64] = std::array::from_fn(|_| None);
        let sps_id = usize::from(sps.sps_id);
        let pps_id = usize::from(pps.pps_id);
        sps_table[sps_id] = Some(sps.clone());
        pps_table[pps_id] = Some(pps);

        let mut dpb = HevcDpb::default();
        let mut pocs = Vec::new();
        for (i, nal) in nals[3..].iter().enumerate() {
            let sh = HevcSliceHeader::parse(nal, &sps_table, &pps_table, None)
                .unwrap_or_else(|e| panic!("slice {i} parse failed: {e}"));
            assert!(sh.first_slice_segment_in_pic_flag);
            assert!((sh.slice_data_byte_offset as usize) <= nal.len());
            if i == 0 {
                assert!(sh.nal_header.is_idr());
                assert_eq!(sh.slice_type, HEVC_SLICE_I);
            } else {
                assert!(!sh.nal_header.is_idr());
            }
            let poc = dpb.compute_poc(&sps, &sh);
            pocs.push(poc);
            let (_drained, ref_state) = dpb.prepare_picture(&sps, &sh, poc);
            if i > 0 {
                let lists = ref_state.build_ref_lists(&sh);
                assert_ne!(
                    lists[0][0], 0xFF,
                    "P-slice {i} must reference prior picture"
                );
            }
            let _ = dpb.commit_picture(
                &sps,
                HevcDpbPic {
                    surface_slot: i,
                    poc,
                    pts: (i as i64) * 3000,
                    is_reference: true,
                    is_long_term: false,
                    needs_output: true,
                    rps_role: HevcRpsRole::Unused,
                },
            );
        }
        assert_eq!(pocs, [0, 1, 2, 3]);
    }

    #[test]
    fn rejects_unsupported_10bit_and_non_420_sps_cleanly() {
        let sps_10bit = HevcSps::parse(&build_synthetic_sps(1, 2, 0)).expect("parse 10-bit SPS");
        assert_eq!(sps_10bit.bit_depth_luma_minus8, 2);
        assert!(matches!(
            sps_10bit.check_vaapi_main_8bit(),
            Err(CodecError::UnsupportedProfile(_))
        ));

        let sps_422 = HevcSps::parse(&build_synthetic_sps(2, 0, 0)).expect("parse 4:2:2 SPS");
        assert_eq!(sps_422.chroma_format_idc, 2);
        assert!(matches!(
            sps_422.check_vaapi_main_8bit(),
            Err(CodecError::UnsupportedProfile(_))
        ));

        let sps_444 = HevcSps::parse(&build_synthetic_sps(3, 0, 0)).expect("parse 4:4:4 SPS");
        assert_eq!(sps_444.chroma_format_idc, 3);
        assert!(matches!(
            sps_444.check_vaapi_main_8bit(),
            Err(CodecError::UnsupportedProfile(_))
        ));

        let sps_cropped =
            HevcSps::parse(&build_synthetic_sps(1, 0, 4)).expect("parse cropped 4:2:0 SPS");
        assert_eq!(
            (sps_cropped.display_width, sps_cropped.display_height),
            (248, 256)
        );
        sps_cropped.check_vaapi_main_8bit().expect("8-bit 4:2:0 ok");

        // Conformance crop exceeding coded width must fail with InvalidBitstream.
        assert!(matches!(
            HevcSps::parse(&build_synthetic_sps(1, 0, 200)),
            Err(CodecError::InvalidBitstream(_))
        ));
    }

    #[test]
    fn hvcc_extradata_valid_and_malformed_cases() {
        let data = fixture("pattern_256x256_4f.h265");
        let nals = split_annexb_nals(&data).unwrap();
        let mut hvcc = vec![0_u8; 23];
        hvcc[0] = 1; // configurationVersion
        hvcc[21] = 0xFF; // lengthSizeMinusOne = 3 -> 4 bytes
        hvcc[22] = 3; // numOfArrays (VPS, SPS, PPS)
        for (nal_type, nal) in [(NAL_VPS, nals[0]), (NAL_SPS, nals[1]), (NAL_PPS, nals[2])] {
            hvcc.push(0x80 | nal_type);
            hvcc.extend_from_slice(&1_u16.to_be_bytes());
            hvcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            hvcc.extend_from_slice(nal);
        }
        let parsed = HevcExtradata::parse(&hvcc).expect("valid hvcC");
        assert_eq!(parsed.nal_length_size, Some(4));
        assert_eq!(parsed.param_nals.len(), 3);
        let mut lp_pkt = Vec::new();
        lp_pkt.extend_from_slice(&(nals[3].len() as u32).to_be_bytes());
        lp_pkt.extend_from_slice(nals[3]);
        let split = parsed.split_packet(&lp_pkt).expect("split length-prefixed");
        assert_eq!(split, vec![nals[3]]);

        // Malformed hvcC records must return InvalidBitstream without panicking.
        for bad in [
            vec![1_u8; 10], // shorter than 23 bytes
            vec![2_u8; 23], // wrong configurationVersion
            {
                let mut v = vec![0_u8; 23];
                v[0] = 1;
                v[22] = 1; // claims 1 array but truncated
                v
            },
            {
                let mut v = vec![0_u8; 23];
                v[0] = 1;
                v[22] = 1;
                v.extend_from_slice(&[0xA0, 0, 1, 0, 1, 0x40]); // nal_len=1 (< 2)
                v
            },
            {
                let mut v = vec![0_u8; 23];
                v[0] = 1;
                v[22] = 1;
                v.extend_from_slice(&[0xA0, 0, 1, 0xFF, 0xFF, 0x40, 0x01]); // length OOB
                v
            },
        ] {
            assert!(
                matches!(
                    HevcExtradata::parse(&bad),
                    Err(CodecError::InvalidBitstream(_))
                ),
                "bad hvcC {bad:?} must fail"
            );
        }
    }

    #[test]
    fn fuzz_malformed_truncated_oversized_hevc_nals_zero_panics() {
        let mut sps_table: [Option<HevcSps>; 16] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<HevcPps>; 64] = std::array::from_fn(|_| None);
        let data = fixture("pattern_256x256_4f.h265");
        let nals = split_annexb_nals(&data).unwrap();
        let valid_sps = HevcSps::parse(nals[1]).unwrap();
        let valid_pps = HevcPps::parse(nals[2]).unwrap();
        sps_table[0] = Some(valid_sps);
        pps_table[0] = Some(valid_pps);

        // Deterministic xorshift64 fuzzing across VPS, SPS, PPS, slice header, and hvcC.
        let mut state = 0x5EED_C0DE_4E7C_2650_u64;
        let mut next = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        for case in 0..256_usize {
            let len = (next() as usize) % 256;
            let mut buf: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if buf.len() >= 2 {
                let ntype = match case % 5 {
                    0 => NAL_VPS,
                    1 => NAL_SPS,
                    2 => NAL_PPS,
                    3 => NAL_IDR_W_RADL,
                    _ => NAL_TRAIL_R,
                };
                buf[0] = ntype << 1;
                buf[1] = 0x01;
            }
            let _ = HevcVps::parse(&buf);
            let _ = HevcSps::parse(&buf);
            let _ = HevcPps::parse(&buf);
            let _ = HevcSliceHeader::parse(&buf, &sps_table, &pps_table, None);
            let _ = HevcExtradata::parse(&buf);
        }

        // All truncations of real fixture NALs must never panic.
        for nal in &nals {
            for cut in 0..nal.len() {
                let slice = &nal[..cut];
                let _ = HevcVps::parse(slice);
                let _ = HevcSps::parse(slice);
                let _ = HevcPps::parse(slice);
                let _ = HevcSliceHeader::parse(slice, &sps_table, &pps_table, None);
            }
        }
    }

    #[test]
    fn dpb_bframe_reordering_and_ref_pic_lists() {
        let mut sps = HevcSps::parse(&build_synthetic_sps(1, 0, 0)).unwrap();
        sps.max_dec_pic_buffering_minus1[0] = 4;
        sps.max_num_reorder_pics[0] = 2;

        let mut dpb = HevcDpb::default();
        let make_sh =
            |nal_type: u8, slice_type: u8, poc_lsb: u32, st_rps: ShortTermRps| HevcSliceHeader {
                nal_header: HevcNalHeader {
                    nal_unit_type: nal_type,
                    nuh_layer_id: 0,
                    nuh_temporal_id_plus1: 1,
                },
                first_slice_segment_in_pic_flag: true,
                no_output_of_prior_pics_flag: false,
                pps_id: 0,
                sps_id: 0,
                dependent_slice_segment_flag: false,
                slice_segment_address: 0,
                slice_type,
                pic_output_flag: true,
                colour_plane_id: 0,
                slice_pic_order_cnt_lsb: poc_lsb,
                active_st_rps: st_rps,
                st_rps_bits: 0,
                long_term_entries: Vec::new(),
                slice_temporal_mvp_enabled_flag: false,
                slice_sao_luma_flag: false,
                slice_sao_chroma_flag: false,
                num_ref_idx_l0_active_minus1: 0,
                num_ref_idx_l1_active_minus1: 0,
                ref_pic_list_modification_flag_l0: false,
                list_entry_l0: Vec::new(),
                ref_pic_list_modification_flag_l1: false,
                list_entry_l1: Vec::new(),
                mvd_l1_zero_flag: false,
                cabac_init_flag: false,
                collocated_from_l0_flag: true,
                collocated_ref_idx: 0xFF,
                pred_weight: HevcPredWeightTable::default(),
                five_minus_max_num_merge_cand: 0,
                slice_qp_delta: 0,
                slice_cb_qp_offset: 0,
                slice_cr_qp_offset: 0,
                slice_deblocking_filter_disabled_flag: false,
                slice_beta_offset_div2: 0,
                slice_tc_offset_div2: 0,
                slice_loop_filter_across_slices_enabled_flag: true,
                num_entry_point_offsets: 0,
                entry_offset_to_subset_array: 0,
                slice_data_byte_offset: 4,
                slice_data_num_emu_prevn_bytes: 0,
            };

        // Decode order: I(0), P(3), B(1), B(2) -> display order must be [0, 1, 2, 3].
        let mut emitted = Vec::new();

        // 1. IDR POC=0
        let sh0 = make_sh(NAL_IDR_W_RADL, HEVC_SLICE_I, 0, ShortTermRps::default());
        let poc0 = dpb.compute_poc(&sps, &sh0);
        assert_eq!(poc0, 0);
        let (_, _) = dpb.prepare_picture(&sps, &sh0, poc0);
        emitted.extend(dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 0,
                poc: poc0,
                pts: 0,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        ));

        // 2. P POC=3 referencing POC=0 (-3)
        let sh3 = make_sh(
            NAL_TRAIL_R,
            HEVC_SLICE_P,
            3,
            ShortTermRps {
                delta_poc_s0: vec![-3],
                used_s0: vec![true],
                delta_poc_s1: Vec::new(),
                used_s1: Vec::new(),
            },
        );
        let poc3 = dpb.compute_poc(&sps, &sh3);
        assert_eq!(poc3, 3);
        let (_, ref3) = dpb.prepare_picture(&sps, &sh3, poc3);
        let lists3 = ref3.build_ref_lists(&sh3);
        assert_eq!(lists3[0][0], 0);
        assert_eq!(ref3.ref_frames[0].poc, 0);
        emitted.extend(dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 1,
                poc: poc3,
                pts: 3000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        ));

        // 3. B POC=1 referencing POC=0 (-1, before) and POC=3 (+2, after)
        let sh1 = make_sh(
            NAL_TRAIL_R,
            HEVC_SLICE_B,
            1,
            ShortTermRps {
                delta_poc_s0: vec![-1],
                used_s0: vec![true],
                delta_poc_s1: vec![2],
                used_s1: vec![true],
            },
        );
        let poc1 = dpb.compute_poc(&sps, &sh1);
        assert_eq!(poc1, 1);
        let (_, ref1) = dpb.prepare_picture(&sps, &sh1, poc1);
        let lists1 = ref1.build_ref_lists(&sh1);
        assert_eq!(ref1.ref_frames[usize::from(lists1[0][0])].poc, 0);
        assert_eq!(ref1.ref_frames[usize::from(lists1[1][0])].poc, 3);
        emitted.extend(dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 2,
                poc: poc1,
                pts: 1000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        ));

        // 4. B POC=2 referencing POC=1 (-1, before) and POC=3 (+1, after)
        let sh2 = make_sh(
            NAL_TRAIL_N,
            HEVC_SLICE_B,
            2,
            ShortTermRps {
                delta_poc_s0: vec![-1],
                used_s0: vec![true],
                delta_poc_s1: vec![1],
                used_s1: vec![true],
            },
        );
        let poc2 = dpb.compute_poc(&sps, &sh2);
        assert_eq!(poc2, 2);
        let (_, ref2) = dpb.prepare_picture(&sps, &sh2, poc2);
        let lists2 = ref2.build_ref_lists(&sh2);
        assert_eq!(ref2.ref_frames[usize::from(lists2[0][0])].poc, 1);
        assert_eq!(ref2.ref_frames[usize::from(lists2[1][0])].poc, 3);
        emitted.extend(dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 3,
                poc: poc2,
                pts: 2000,
                is_reference: false,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        ));

        emitted.extend(dpb.drain_all_output());
        let pocs: Vec<i32> = emitted.iter().map(|p| p.poc).collect();
        let pts: Vec<i64> = emitted.iter().map(|p| p.pts).collect();
        assert_eq!(pocs, [0, 1, 2, 3]);
        assert_eq!(pts, [0, 1000, 2000, 3000]);
        assert!(dpb.is_slot_in_use(1));
        dpb.reset();
        assert!(!dpb.is_slot_in_use(1));
    }

    #[test]
    fn inter_rps_prediction_and_uniform_tiles() {
        // Test inter_ref_pic_set_prediction_flag=1 deriving S0=[-1,-2] from S0=[-1] with delta_rps=-1.
        let base = ShortTermRps {
            delta_poc_s0: vec![-1],
            used_s0: vec![true],
            delta_poc_s1: Vec::new(),
            used_s1: Vec::new(),
        };
        let mut w = BitWriter::new();
        w.push_bit(1); // inter_ref_pic_set_prediction_flag = 1
        w.push_bit(1); // delta_rps_sign = 1 (negative)
        w.push_ue(0); // abs_delta_rps_minus1 = 0 -> delta_rps = -1
        // ref_total = 1 -> loop j in 0..=1:
        w.push_bit(1); // used_by_curr_pic_flag[0] = 1 -> dPoc = -1 + -1 = -2
        w.push_bit(1); // used_by_curr_pic_flag[1] = 1 -> dPoc = -1
        w.push_bit(1); // stop bit
        while w.used != 0 {
            w.push_bit(0);
        }
        let mut br = RbspReader::new(&w.bytes);
        let derived = parse_st_ref_pic_set(&mut br, 1, 2, &[base]).expect("inter-RPS");
        assert_eq!(derived.delta_poc_s0, [-1, -2]);
        assert_eq!(derived.used_s0, [true, true]);
        assert!(derived.delta_poc_s1.is_empty());

        // Test uniform tile dimension computation on a 256x256 (4x4 CTB64) picture with 2x2 tiles.
        let sps = HevcSps::parse(&build_synthetic_sps(1, 0, 0)).unwrap();
        let data = fixture("pattern_256x256_4f.h265");
        let nals = split_annexb_nals(&data).unwrap();
        let mut pps = HevcPps::parse(nals[2]).unwrap();
        pps.tiles_enabled_flag = true;
        pps.num_tile_columns_minus1 = 1;
        pps.num_tile_rows_minus1 = 1;
        pps.uniform_spacing_flag = true;
        let (cols, rows) = pps.resolved_tile_dims(&sps).expect("uniform 2x2 tiles");
        assert_eq!(cols[0], 1); // 2 CTBs -> minus1 = 1
        assert_eq!(rows[0], 1); // 2 CTBs -> minus1 = 1
    }

    fn build_synthetic_sps_with_profile(
        profile_idc: u32,
        compat_flags: u32,
        chroma_format_idc: u32,
        bit_depth_minus8: u32,
        lt_sps_pocs: Option<&[(u32, bool)]>,
        sps_range_ext: bool,
        sps_scc_ext: bool,
    ) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.push_bits(0, 4); // vps_id
        w.push_bits(0, 3); // max_sub_layers_minus1
        w.push_bit(1); // temporal_id_nesting_flag
        w.push_bits(0, 2); // general_profile_space
        w.push_bit(0); // general_tier_flag
        w.push_bits(profile_idc, 5);
        w.push_bits(compat_flags, 32);
        w.push_bits(0, 24); // constraint hi
        w.push_bits(0, 24); // constraint lo
        w.push_bits(93, 8); // level 3.1
        w.push_ue(0); // sps_id
        w.push_ue(chroma_format_idc);
        if chroma_format_idc == 3 {
            w.push_bit(0); // separate_colour_plane_flag
        }
        w.push_ue(256); // pic_width_in_luma_samples
        w.push_ue(256); // pic_height_in_luma_samples
        w.push_bit(0); // conformance_window_flag
        w.push_ue(bit_depth_minus8);
        w.push_ue(bit_depth_minus8);
        w.push_ue(4); // log2_max_pic_order_cnt_lsb_minus4 = 4 (8-bit POC, MaxPicOrderCntLsb = 256)
        w.push_bit(0); // sub_layer_ordering_info_present_flag
        w.push_ue(5); // max_dec_pic_buffering_minus1 = 5 (6 DPB frames)
        w.push_ue(3); // max_num_reorder_pics = 3
        w.push_ue(0); // max_latency_increase_plus1
        w.push_ue(0); // log2_min_luma_coding_block_size_minus3 (8)
        w.push_ue(3); // log2_diff_max_min_luma_coding_block_size (64)
        w.push_ue(0); // log2_min_luma_transform_block_size_minus2 (4)
        w.push_ue(3); // log2_diff_max_min_luma_transform_block_size (32)
        w.push_ue(0); // max_transform_hierarchy_depth_inter
        w.push_ue(0); // max_transform_hierarchy_depth_intra
        w.push_bit(0); // scaling_list_enabled_flag
        w.push_bit(0); // amp_enabled_flag
        w.push_bit(0); // sao_enabled_flag
        w.push_bit(0); // pcm_enabled_flag
        w.push_ue(0); // num_short_term_ref_pic_sets
        if let Some(lt_entries) = lt_sps_pocs {
            w.push_bit(1); // long_term_ref_pics_present_flag
            w.push_ue(lt_entries.len() as u32);
            for &(poc_lsb, used) in lt_entries {
                w.push_bits(poc_lsb, 8);
                w.push_bit(u8::from(used));
            }
        } else {
            w.push_bit(0); // long_term_ref_pics_present_flag
        }
        w.push_bit(0); // sps_temporal_mvp_enabled_flag
        w.push_bit(1); // strong_intra_smoothing_enabled_flag
        w.push_bit(0); // vui_parameters_present_flag
        if sps_range_ext || sps_scc_ext {
            w.push_bit(1); // sps_extension_present_flag
            w.push_bit(u8::from(sps_range_ext));
            w.push_bit(0); // multilayer
            w.push_bit(0); // 3d
            w.push_bit(u8::from(sps_scc_ext));
            w.push_bits(0, 4);
        } else {
            w.push_bit(0); // sps_extension_present_flag
        }
        w.into_nal(NAL_SPS)
    }

    fn build_synthetic_pps(pps_range_ext: bool, pps_scc_ext: bool) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.push_ue(0); // pps_id
        w.push_ue(0); // sps_id
        w.push_bit(0); // dependent_slice_segments_enabled_flag
        w.push_bit(0); // output_flag_present_flag
        w.push_bits(0, 3); // num_extra_slice_header_bits
        w.push_bit(0); // sign_data_hiding_enabled_flag
        w.push_bit(0); // cabac_init_present_flag
        w.push_ue(0); // num_ref_idx_l0_default_active_minus1
        w.push_ue(0); // num_ref_idx_l1_default_active_minus1
        w.push_se(0); // init_qp_minus26
        w.push_bit(0); // constrained_intra_pred_flag
        w.push_bit(0); // transform_skip_enabled_flag
        w.push_bit(0); // cu_qp_delta_enabled_flag
        w.push_se(0); // pps_cb_qp_offset
        w.push_se(0); // pps_cr_qp_offset
        w.push_bit(0); // pps_slice_chroma_qp_offsets_present_flag
        w.push_bit(0); // weighted_pred_flag
        w.push_bit(0); // weighted_bipred_flag
        w.push_bit(0); // transquant_bypass_enabled_flag
        w.push_bit(0); // tiles_enabled_flag
        w.push_bit(0); // entropy_coding_sync_enabled_flag
        w.push_bit(1); // pps_loop_filter_across_slices_enabled_flag
        w.push_bit(0); // deblocking_filter_control_present_flag
        w.push_bit(0); // pps_scaling_list_data_present_flag
        w.push_bit(0); // lists_modification_present_flag
        w.push_ue(0); // log2_parallel_merge_level_minus2
        w.push_bit(0); // slice_segment_header_extension_present_flag
        if pps_range_ext || pps_scc_ext {
            w.push_bit(1); // pps_extension_present_flag
            w.push_bit(u8::from(pps_range_ext));
            w.push_bit(0); // multilayer
            w.push_bit(0); // 3d
            w.push_bit(u8::from(pps_scc_ext));
            w.push_bits(0, 4);
        } else {
            w.push_bit(0); // pps_extension_present_flag
        }
        w.into_nal(NAL_PPS)
    }

    /// Builds a real HEVC slice NAL (parsed via `HevcSliceHeader::parse`) with an inline ST-RPS
    /// and optional long-term RPS entries (`sps` has 8-bit `slice_pic_order_cnt_lsb`).
    #[allow(clippy::too_many_arguments)]
    fn build_synthetic_slice_nal(
        nal_type: u8,
        slice_type: u8,
        no_output_of_prior_pics: bool,
        poc_lsb: u32,
        neg_deltas: &[(u32, bool)],
        pos_deltas: &[(u32, bool)],
        lt_sps_entries: Option<&[(u32, Option<u32>)]>,
        lt_pic_entries: Option<&[(u32, bool, Option<u32>)]>,
    ) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.push_bit(1); // first_slice_segment_in_pic_flag
        let is_irap = (NAL_BLA_W_LP..=NAL_CRA_NUT).contains(&nal_type);
        let is_idr = matches!(nal_type, NAL_IDR_W_RADL | NAL_IDR_N_LP);
        if is_irap {
            w.push_bit(u8::from(no_output_of_prior_pics));
        }
        w.push_ue(0); // slice_pic_parameter_set_id
        w.push_ue(u32::from(slice_type));
        if !is_idr {
            w.push_bits(poc_lsb, 8);
            w.push_bit(0); // short_term_ref_pic_set_sps_flag = 0 (inline)
            w.push_ue(neg_deltas.len() as u32);
            w.push_ue(pos_deltas.len() as u32);
            for &(d_minus1, used) in neg_deltas {
                w.push_ue(d_minus1);
                w.push_bit(u8::from(used));
            }
            for &(d_minus1, used) in pos_deltas {
                w.push_ue(d_minus1);
                w.push_bit(u8::from(used));
            }
            if lt_sps_entries.is_some() || lt_pic_entries.is_some() {
                let sps_lt = lt_sps_entries.unwrap_or(&[]);
                let pic_lt = lt_pic_entries.unwrap_or(&[]);
                if lt_sps_entries.is_some() {
                    w.push_ue(sps_lt.len() as u32);
                }
                w.push_ue(pic_lt.len() as u32);
                for &(lt_idx, msb_cycle) in sps_lt {
                    // Caller defines 2 SPS LT entries -> 1 bit for lt_idx_sps.
                    w.push_bits(lt_idx, 1);
                    if let Some(cycle) = msb_cycle {
                        w.push_bit(1);
                        w.push_ue(cycle);
                    } else {
                        w.push_bit(0);
                    }
                }
                for &(lt_poc_lsb, used, msb_cycle) in pic_lt {
                    w.push_bits(lt_poc_lsb, 8);
                    w.push_bit(u8::from(used));
                    if let Some(cycle) = msb_cycle {
                        w.push_bit(1);
                        w.push_ue(cycle);
                    } else {
                        w.push_bit(0);
                    }
                }
            }
        }
        if slice_type == HEVC_SLICE_P || slice_type == HEVC_SLICE_B {
            w.push_bit(0); // num_ref_idx_active_override_flag
            if slice_type == HEVC_SLICE_B {
                w.push_bit(0); // mvd_l1_zero_flag
            }
            w.push_ue(0); // five_minus_max_num_merge_cand
        }
        w.push_se(0); // slice_qp_delta
        w.push_bit(1); // slice_loop_filter_across_slices_enabled_flag
        // `byte_alignment()` + 1 dummy slice-data byte.
        w.push_bit(1);
        while w.used != 0 {
            w.push_bit(0);
        }
        w.push_bits(0xAA, 8);
        w.into_nal(nal_type)
    }

    #[test]
    fn midstream_cra_poc_past_256_and_rasl_references() {
        // Real bitstream-parsed SPS (8-bit POC, MaxPicOrderCntLsb = 256) + PPS.
        let sps_nal = build_synthetic_sps_with_profile(1, 0, 1, 0, None, false, false);
        let pps_nal = build_synthetic_pps(false, false);
        let sps = HevcSps::parse(&sps_nal).expect("parse SPS");
        let pps = HevcPps::parse(&pps_nal).expect("parse PPS");
        sps.check_vaapi_main_8bit().expect("Main profile ok");
        pps.check_vaapi_main_8bit().expect("Main PPS ok");

        let mut sps_table: [Option<HevcSps>; 16] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<HevcPps>; 64] = std::array::from_fn(|_| None);
        sps_table[0] = Some(sps.clone());
        pps_table[0] = Some(pps);

        let mut dpb = HevcDpb::default();
        let mut emitted = Vec::new();
        let mut slot_seq = 0_usize;

        let mut decode_nal =
            |nal: &[u8], pts: i64| -> (bool, Option<(i32, HevcRefState, HevcSliceHeader)>) {
                let sh = HevcSliceHeader::parse(nal, &sps_table, &pps_table, None)
                    .expect("parse slice header");
                if dpb.should_skip_picture(&sh) {
                    return (true, None);
                }
                let poc = dpb.compute_poc(&sps, &sh);
                let (drained, ref_state) = dpb.prepare_picture(&sps, &sh, poc);
                emitted.extend(drained);
                let slot = slot_seq % MAX_HEVC_DPB_FRAMES;
                slot_seq += 1;
                emitted.extend(dpb.commit_picture(
                    &sps,
                    HevcDpbPic {
                        surface_slot: slot,
                        poc,
                        pts,
                        is_reference: true,
                        is_long_term: false,
                        needs_output: sh.pic_output_flag,
                        rps_role: HevcRpsRole::Unused,
                    },
                ));
                (false, Some((poc, ref_state, sh)))
            };

        // 1. Initial IDR at POC 0.
        let idr =
            build_synthetic_slice_nal(NAL_IDR_W_RADL, HEVC_SLICE_I, false, 0, &[], &[], None, None);
        let (skipped, res) = decode_nal(&idr, 0);
        assert!(!skipped);
        assert_eq!(res.unwrap().0, 0);

        // 2. Advance with TRAIL_R frames in steps of 64 past the 8-bit wrap (64..=448), then 496.
        for step_poc in [64_i32, 128, 192, 256, 320, 384, 448, 496] {
            let delta = if step_poc == 496 { 48_u32 } else { 64_u32 };
            let nal = build_synthetic_slice_nal(
                NAL_TRAIL_R,
                HEVC_SLICE_P,
                false,
                (step_poc % 256) as u32,
                &[(delta - 1, true)],
                &[],
                None,
                None,
            );
            let (skipped, res) = decode_nal(&nal, i64::from(step_poc) * 1000);
            assert!(!skipped);
            let (poc, ref_state, sh) = res.unwrap();
            assert_eq!(poc, step_poc);
            let lists = ref_state.build_ref_lists(&sh);
            assert_eq!(
                ref_state.ref_frames[usize::from(lists[0][0])].poc,
                step_poc - delta as i32
            );
        }

        // 3. Mid-stream open-GOP CRA at POC 500 (8-bit lsb = 244), carrying POC 496 in StFoll
        //    (delta = -4, used = false) for its following RASL pictures.
        let cra_500 = build_synthetic_slice_nal(
            NAL_CRA_NUT,
            HEVC_SLICE_I,
            false,
            500 % 256,
            &[(3, false)],
            &[],
            None,
            None,
        );
        let (skipped, res) = decode_nal(&cra_500, 500_000);
        assert!(!skipped);
        let (cra_poc, cra_refs, cra_sh) = res.unwrap();
        assert!(cra_sh.nal_header.is_cra());
        assert_eq!(
            cra_poc, 500,
            "mid-stream CRA must preserve PicOrderCntMsb=256 (POC 500, not 244)"
        );
        assert!(
            cra_refs.ref_frames.iter().any(|p| p.poc == 496),
            "mid-stream CRA must keep pre-CRA reference POC 496 in DPB for RASL pictures"
        );

        // 4. RASL_R at POC 498 (lsb = 242) referencing POC 496 (-2) and CRA POC 500 (+2).
        let rasl_498 = build_synthetic_slice_nal(
            NAL_RASL_R,
            HEVC_SLICE_B,
            false,
            498 % 256,
            &[(1, true)],
            &[(1, true)],
            None,
            None,
        );
        let (skipped, res) = decode_nal(&rasl_498, 498_000);
        assert!(
            !skipped,
            "RASL associated with mid-stream CRA (NoRaslOutputFlag=0) must NOT be skipped"
        );
        let (rasl_poc, rasl_refs, rasl_sh) = res.unwrap();
        assert_eq!(rasl_poc, 498);
        let lists = rasl_refs.build_ref_lists(&rasl_sh);
        assert_eq!(rasl_refs.ref_frames[usize::from(lists[0][0])].poc, 496);
        assert_eq!(rasl_refs.ref_frames[usize::from(lists[1][0])].poc, 500);

        // 5. RASL_N at POC 499 (lsb = 243) referencing POC 498 (-1) and CRA POC 500 (+1).
        let rasl_499 = build_synthetic_slice_nal(
            NAL_RASL_N,
            HEVC_SLICE_B,
            false,
            499 % 256,
            &[(0, true)],
            &[(0, true)],
            None,
            None,
        );
        let (skipped, res) = decode_nal(&rasl_499, 499_000);
        assert!(!skipped);
        let (rasl_poc, rasl_refs, rasl_sh) = res.unwrap();
        assert_eq!(rasl_poc, 499);
        let lists = rasl_refs.build_ref_lists(&rasl_sh);
        assert_eq!(rasl_refs.ref_frames[usize::from(lists[0][0])].poc, 498);
        assert_eq!(rasl_refs.ref_frames[usize::from(lists[1][0])].poc, 500);

        // 6. TRAIL_R at POC 501 (lsb = 245) referencing CRA POC 500 (-1).
        let trail_501 = build_synthetic_slice_nal(
            NAL_TRAIL_R,
            HEVC_SLICE_P,
            false,
            501 % 256,
            &[(0, true)],
            &[],
            None,
            None,
        );
        let (skipped, res) = decode_nal(&trail_501, 501_000);
        assert!(!skipped);
        let (trail_poc, trail_refs, trail_sh) = res.unwrap();
        assert_eq!(trail_poc, 501);
        let lists = trail_refs.build_ref_lists(&trail_sh);
        assert_eq!(trail_refs.ref_frames[usize::from(lists[0][0])].poc, 500);

        emitted.extend(dpb.drain_all_output());
        let tail_pocs: Vec<i32> = emitted.iter().rev().take(5).rev().map(|p| p.poc).collect();
        assert_eq!(
            tail_pocs,
            [496, 498, 499, 500, 501],
            "display order across mid-stream CRA must remain strictly monotonic"
        );
    }

    #[test]
    fn no_rasl_output_flag_at_first_pic_eos_flush_and_bla_with_leading_pics() {
        let sps_nal = build_synthetic_sps_with_profile(1, 0, 1, 0, None, false, false);
        let pps_nal = build_synthetic_pps(false, false);
        let sps = HevcSps::parse(&sps_nal).unwrap();
        let pps = HevcPps::parse(&pps_nal).unwrap();
        let mut sps_table: [Option<HevcSps>; 16] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<HevcPps>; 64] = std::array::from_fn(|_| None);
        sps_table[0] = Some(sps.clone());
        pps_table[0] = Some(pps);

        let parse_sh = |nal: &[u8]| {
            HevcSliceHeader::parse(nal, &sps_table, &pps_table, None).expect("parse slice")
        };

        // --- Case 1: First picture in bitstream is a CRA (NoRaslOutputFlag = 1) ---
        let mut dpb = HevcDpb::default();
        let cra_first = parse_sh(&build_synthetic_slice_nal(
            NAL_CRA_NUT,
            HEVC_SLICE_I,
            false,
            40,
            &[],
            &[],
            None,
            None,
        ));
        assert!(!dpb.should_skip_picture(&cra_first));
        let poc = dpb.compute_poc(&sps, &cra_first);
        assert_eq!(poc, 40, "first-picture CRA gets MSB=0 + signalled lsb=40");
        let (drained, refs) = dpb.prepare_picture(&sps, &cra_first, poc);
        assert!(drained.is_empty());
        assert!(refs.ref_frames.is_empty());
        let _ = dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 0,
                poc,
                pts: 40_000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        );

        // RASL following first-picture CRA MUST be skipped.
        let rasl_after_first = parse_sh(&build_synthetic_slice_nal(
            NAL_RASL_R,
            HEVC_SLICE_B,
            false,
            38,
            &[(1, true)],
            &[(1, true)],
            None,
            None,
        ));
        assert!(
            dpb.should_skip_picture(&rasl_after_first),
            "RASL after first-picture CRA (NoRaslOutputFlag=1) must be skipped"
        );

        // RADL following first-picture CRA MUST be decoded and find the CRA at POC 40.
        let radl_after_first = parse_sh(&build_synthetic_slice_nal(
            NAL_RADL_R,
            HEVC_SLICE_P,
            false,
            39,
            &[],
            &[(0, true)],
            None,
            None,
        ));
        assert!(!dpb.should_skip_picture(&radl_after_first));
        let radl_poc = dpb.compute_poc(&sps, &radl_after_first);
        assert_eq!(radl_poc, 39);
        let (_, radl_refs) = dpb.prepare_picture(&sps, &radl_after_first, radl_poc);
        let lists = radl_refs.build_ref_lists(&radl_after_first);
        assert_eq!(radl_refs.ref_frames[usize::from(lists[0][0])].poc, 40);

        // --- Case 2: Mid-stream EOS (NAL 36/37) followed by CRA (NoRaslOutputFlag = 1) ---
        // Advance past 256 so MSB is non-zero before EOS.
        for &(p_lsb, d_m1, slot) in &[
            (104_u32, 63_u32, 1_usize),
            (168, 63, 2),
            (232, 63, 3),
            (40, 63, 4), // POC 296 (msb=256, lsb=40)
        ] {
            let sh = parse_sh(&build_synthetic_slice_nal(
                NAL_TRAIL_R,
                HEVC_SLICE_P,
                false,
                p_lsb,
                &[(d_m1, true)],
                &[],
                None,
                None,
            ));
            let p = dpb.compute_poc(&sps, &sh);
            let _ = dpb.prepare_picture(&sps, &sh, p);
            let _ = dpb.commit_picture(
                &sps,
                HevcDpbPic {
                    surface_slot: slot,
                    poc: p,
                    pts: i64::from(p) * 1000,
                    is_reference: true,
                    is_long_term: false,
                    needs_output: true,
                    rps_role: HevcRpsRole::Unused,
                },
            );
        }

        let eos_hdr = HevcNalHeader::parse(&[NAL_EOS_NUT << 1, 0x01]).expect("EOS header");
        let eob_hdr = HevcNalHeader::parse(&[NAL_EOB_NUT << 1, 0x01]).expect("EOB header");
        assert!(eos_hdr.is_eos_or_eob() && eob_hdr.is_eos_or_eob());
        dpb.mark_eos();
        let cra_after_eos = parse_sh(&build_synthetic_slice_nal(
            NAL_CRA_NUT,
            HEVC_SLICE_I,
            false,
            12,
            &[(3, false)],
            &[],
            None,
            None,
        ));
        let poc = dpb.compute_poc(&sps, &cra_after_eos);
        assert_eq!(poc, 12, "CRA after EOS must reset PicOrderCntMsb to 0");
        let (drained, refs) = dpb.prepare_picture(&sps, &cra_after_eos, poc);
        assert!(
            !drained.is_empty(),
            "CRA after EOS with no_output_of_prior_pics_flag=0 must drain prior CVS output"
        );
        assert!(
            refs.ref_frames.is_empty(),
            "CRA after EOS (NoRaslOutputFlag=1) must empty reference set"
        );
        let _ = dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 5,
                poc,
                pts: 12_000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        );
        let rasl_after_eos = parse_sh(&build_synthetic_slice_nal(
            NAL_RASL_N,
            HEVC_SLICE_B,
            false,
            10,
            &[(1, true)],
            &[(1, true)],
            None,
            None,
        ));
        assert!(
            dpb.should_skip_picture(&rasl_after_eos),
            "RASL after EOS+CRA must be skipped"
        );

        // --- Case 3: Mid-stream BLA with non-zero lsb, RASL (skipped), and RADL (decoded) ---
        let bla = parse_sh(&build_synthetic_slice_nal(
            NAL_BLA_W_LP,
            HEVC_SLICE_I,
            false,
            20,
            &[],
            &[],
            None,
            None,
        ));
        let bla_poc = dpb.compute_poc(&sps, &bla);
        assert_eq!(
            bla_poc, 20,
            "BLA must receive MSB=0 + signalled lsb (20), NOT 0"
        );
        let (drained, refs) = dpb.prepare_picture(&sps, &bla, bla_poc);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].poc, 12);
        assert!(refs.ref_frames.is_empty());
        let _ = dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 6,
                poc: bla_poc,
                pts: 20_000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        );

        let rasl_after_bla = parse_sh(&build_synthetic_slice_nal(
            NAL_RASL_R,
            HEVC_SLICE_B,
            false,
            18,
            &[(1, true)],
            &[(1, true)],
            None,
            None,
        ));
        assert!(
            dpb.should_skip_picture(&rasl_after_bla),
            "RASL after BLA must be skipped"
        );

        let radl_after_bla = parse_sh(&build_synthetic_slice_nal(
            NAL_RADL_R,
            HEVC_SLICE_P,
            false,
            19,
            &[],
            &[(0, true)],
            None,
            None,
        ));
        assert!(!dpb.should_skip_picture(&radl_after_bla));
        let radl_poc = dpb.compute_poc(&sps, &radl_after_bla);
        assert_eq!(radl_poc, 19);
        let (_, radl_refs) = dpb.prepare_picture(&sps, &radl_after_bla, radl_poc);
        let lists = radl_refs.build_ref_lists(&radl_after_bla);
        assert_eq!(
            radl_refs.ref_frames[usize::from(lists[0][0])].poc,
            20,
            "RADL after BLA must find BLA at POC 20"
        );

        // BLA at lsb=1 followed by wrapped RADL at lsb=255 -> RADL POC = -1 referencing BLA POC 1.
        let bla_wrap = parse_sh(&build_synthetic_slice_nal(
            NAL_BLA_W_RADL,
            HEVC_SLICE_I,
            true,
            1,
            &[],
            &[],
            None,
            None,
        ));
        let bla_wrap_poc = dpb.compute_poc(&sps, &bla_wrap);
        assert_eq!(bla_wrap_poc, 1);
        let (drained, _) = dpb.prepare_picture(&sps, &bla_wrap, bla_wrap_poc);
        assert!(
            drained.is_empty(),
            "no_output_of_prior_pics_flag=1 must discard prior output"
        );
        let _ = dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 7,
                poc: bla_wrap_poc,
                pts: 1_000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        );
        let radl_wrap = parse_sh(&build_synthetic_slice_nal(
            NAL_RADL_N,
            HEVC_SLICE_P,
            false,
            255,
            &[],
            &[(1, true)], // delta = +2 -> -1 + 2 = 1
            None,
            None,
        ));
        let radl_wrap_poc = dpb.compute_poc(&sps, &radl_wrap);
        assert_eq!(radl_wrap_poc, -1);
        let (_, radl_wrap_refs) = dpb.prepare_picture(&sps, &radl_wrap, radl_wrap_poc);
        let lists = radl_wrap_refs.build_ref_lists(&radl_wrap);
        assert_eq!(radl_wrap_refs.ref_frames[usize::from(lists[0][0])].poc, 1);

        // --- Case 4: After flush (`dpb.reset()`) landing on open-GOP CRA ---
        dpb.reset();
        let cra_after_flush = parse_sh(&build_synthetic_slice_nal(
            NAL_CRA_NUT,
            HEVC_SLICE_I,
            false,
            244,
            &[(3, false)],
            &[],
            None,
            None,
        ));
        let flush_cra_poc = dpb.compute_poc(&sps, &cra_after_flush);
        assert_eq!(flush_cra_poc, 244);
        let (_, refs) = dpb.prepare_picture(&sps, &cra_after_flush, flush_cra_poc);
        assert!(refs.ref_frames.is_empty());
        let rasl_after_flush = parse_sh(&build_synthetic_slice_nal(
            NAL_RASL_R,
            HEVC_SLICE_B,
            false,
            242,
            &[(1, true)],
            &[(1, true)],
            None,
            None,
        ));
        assert!(
            dpb.should_skip_picture(&rasl_after_flush),
            "RASL after flush/seek CRA must be skipped"
        );
    }

    #[test]
    fn long_term_msb_accumulation_wrapping_and_lt_before_st_priority() {
        // SPS with 2 long-term SPS entries (indices 0, 1) and 8-bit POC.
        let sps_nal = build_synthetic_sps_with_profile(
            1,
            0,
            1,
            0,
            Some(&[(10, true), (20, true)]),
            false,
            false,
        );
        let pps_nal = build_synthetic_pps(false, false);
        let sps = HevcSps::parse(&sps_nal).unwrap();
        let pps = HevcPps::parse(&pps_nal).unwrap();
        let mut sps_table: [Option<HevcSps>; 16] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<HevcPps>; 64] = std::array::from_fn(|_| None);
        sps_table[0] = Some(sps.clone());
        pps_table[0] = Some(pps);

        // NIT #2: ITU-T H.265 Eq. (7-52) accumulation across delta_poc_msb_present_flag == 0:
        // SPS LT entries: [0: cycle=2, 1: present=false (keeps 2)];
        // Slice LT entries (reset at i == num_lt_sps): [2: cycle=1, 3: present=false (keeps 1), 4: cycle=3 -> 1+3=4].
        let slice_nal = build_synthetic_slice_nal(
            NAL_TRAIL_R,
            HEVC_SLICE_P,
            false,
            50,
            &[],
            &[],
            Some(&[(0, Some(2)), (1, None)]),
            Some(&[(30, true, Some(1)), (40, false, None), (45, true, Some(3))]),
        );
        let sh = HevcSliceHeader::parse(&slice_nal, &sps_table, &pps_table, None)
            .expect("parse LT slice");
        let cycles: Vec<u32> = sh
            .long_term_entries
            .iter()
            .map(|e| e.delta_poc_msb_cycle_lt)
            .collect();
        assert_eq!(cycles, [2, 2, 1, 1, 4]);

        // NIT #1: `curr_poc = i32::MIN` with `delta_poc_msb_present = true` must not panic in debug mode.
        let mut dpb = HevcDpb::default();
        let (_, _) = dpb.prepare_picture(&sps, &sh, i32::MIN);

        // NIT #3: Long-term lookup runs before short-term and excludes already-claimed pictures.
        let mut dpb = HevcDpb::default();
        let _ = dpb.commit_picture(
            &sps,
            HevcDpbPic {
                surface_slot: 0,
                poc: 45,
                pts: 45_000,
                is_reference: true,
                is_long_term: false,
                needs_output: true,
                rps_role: HevcRpsRole::Unused,
            },
        );
        // Slice references POC 45 in BOTH LT (`poc_lsb=45, present=false`) and ST (`delta=-5`).
        let both_nal = build_synthetic_slice_nal(
            NAL_TRAIL_R,
            HEVC_SLICE_P,
            false,
            50,
            &[(4, true)], // 50 - 5 = 45
            &[],
            Some(&[]),
            Some(&[(45, true, None)]),
        );
        let both_sh = HevcSliceHeader::parse(&both_nal, &sps_table, &pps_table, None).unwrap();
        let (_, ref_state) = dpb.prepare_picture(&sps, &both_sh, 50);
        assert_eq!(ref_state.ref_frames.len(), 1);
        assert!(ref_state.ref_frames[0].is_long_term);
        assert_eq!(ref_state.ref_frames[0].rps_role, HevcRpsRole::LtCurr);
        assert_eq!(ref_state.lt_curr, [0]);
        assert!(
            ref_state.st_curr_before.is_empty(),
            "ST lookup must not re-claim a DPB picture already claimed as long-term"
        );
    }

    #[test]
    fn rejects_rext_scc_profiles_and_sps_pps_extensions_cleanly() {
        // 8-bit 4:2:0 RExt (profile_idc=4, compat=0) -> UnsupportedProfile.
        let rext_sps = HevcSps::parse(&build_synthetic_sps_with_profile(
            4, 0, 1, 0, None, false, false,
        ))
        .expect("parse RExt SPS");
        assert!(matches!(
            rext_sps.check_vaapi_main_8bit(),
            Err(CodecError::UnsupportedProfile(_))
        ));

        // 8-bit 4:2:0 SCC (profile_idc=9, compat=0) -> UnsupportedProfile.
        let scc_sps = HevcSps::parse(&build_synthetic_sps_with_profile(
            9, 0, 1, 0, None, false, false,
        ))
        .expect("parse SCC SPS");
        assert!(matches!(
            scc_sps.check_vaapi_main_8bit(),
            Err(CodecError::UnsupportedProfile(_))
        ));

        // Main profile_idc=1 with SPS range or SCC extension enabled -> UnsupportedProfile.
        for (range_ext, scc_ext) in [(true, false), (false, true)] {
            let ext_sps = HevcSps::parse(&build_synthetic_sps_with_profile(
                1, 0, 1, 0, None, range_ext, scc_ext,
            ))
            .expect("parse ext SPS");
            assert!(matches!(
                ext_sps.check_vaapi_main_8bit(),
                Err(CodecError::UnsupportedProfile(_))
            ));
        }

        // 8-bit 4:2:0 Main10-labelled stream with general_profile_compatibility_flag[1] set -> OK.
        let compat_sps = HevcSps::parse(&build_synthetic_sps_with_profile(
            2,
            1_u32 << 30,
            1,
            0,
            None,
            false,
            false,
        ))
        .expect("parse Main-compatible SPS");
        compat_sps
            .check_vaapi_main_8bit()
            .expect("Main-compatible 8-bit 4:2:0 stream must be accepted");

        // PPS with range or SCC extension enabled -> UnsupportedProfile.
        for (range_ext, scc_ext) in [(true, false), (false, true)] {
            let ext_pps =
                HevcPps::parse(&build_synthetic_pps(range_ext, scc_ext)).expect("parse ext PPS");
            assert!(matches!(
                ext_pps.check_vaapi_main_8bit(),
                Err(CodecError::UnsupportedProfile(_))
            ));
        }
    }
}
