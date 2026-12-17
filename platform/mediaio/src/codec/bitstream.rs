//! Bounded pure-Rust H.264 Annex B / `avcC` bitstream, SPS, PPS, slice header, and DPB parser
//! for the Linux VA-API H.264 decoder backend (CODEC-design.md §3.3, WP-4).
//!
//! `libva` does not include a bitstream or reference-picture parser, and Broadsword must never
//! load GPL distro `libavcodec.so`. This module parses H.264 NAL units, parameter sets, slice
//! headers, scaling matrices, POC values, reference picture lists, and DPB markings using
//! bounded, checked arithmetic so malformed or adversarial bitstreams return
//! [`CodecError::InvalidBitstream`] or [`CodecError::UnsupportedProfile`] without panicking.

use crate::codec::types::CodecError;

/// Maximum bytes of a slice NAL inspected when stripping emulation prevention bytes for the
/// slice header (ITU-T H.264 slice headers fit well within 2 KiB even with full weighted
/// prediction tables and MMCO lists).
const MAX_SLICE_HEADER_RBSP_BYTES: usize = 2048;

/// Maximum bytes of an SPS/PPS NAL accepted for RBSP decoding.
const MAX_PARAM_SET_RBSP_BYTES: usize = 4096;

/// Maximum number of NAL units processed from a single packet.
const MAX_NALS_PER_PACKET: usize = 256;

/// Maximum number of DPB reference/reorder slots (ITU-T H.264 Table A-1 ceiling is 16).
pub(crate) const MAX_DPB_FRAMES: usize = 16;

/// Maximum entries in H.264 reference picture lists L0/L1 (VA-API `RefPicList0/1[32]`).
pub(crate) const MAX_REF_LIST_LEN: usize = 32;

/// Maximum number of MMCO operations in `dec_ref_pic_marking()`.
const MAX_MMCO_OPS: usize = 64;

/// Maximum number of `ref_pic_list_modification()` entries per list.
const MAX_RPLM_OPS: usize = 32;

// H.264 Table 8-13 / 8-14 zig-zag scan order -> raster index for 4x4 and 8x8 blocks.
const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

#[rustfmt::skip]
const ZIGZAG_8X8: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

// ITU-T H.264 Table 7-3 / 7-4 default scaling lists (stored in zig-zag order in the spec;
// we convert them to raster order when populating scaling matrices).
const DEFAULT_4X4_INTRA_ZZ: [u8; 16] = [
    6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42,
];
const DEFAULT_4X4_INTER_ZZ: [u8; 16] = [
    10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34,
];

#[rustfmt::skip]
const DEFAULT_8X8_INTRA_ZZ: [u8; 64] = [
     6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23,
    23, 23, 23, 23, 23, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27,
    27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31,
    31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42,
];

#[rustfmt::skip]
const DEFAULT_8X8_INTER_ZZ: [u8; 64] = [
     9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21,
    21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 24, 24, 24, 24,
    24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27,
    27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35,
];

fn zigzag_to_raster_4x4(zz: &[u8; 16]) -> [u8; 16] {
    let mut raster = [16_u8; 16];
    for (i, &pos) in ZIGZAG_4X4.iter().enumerate() {
        raster[pos] = zz[i];
    }
    raster
}

fn zigzag_to_raster_8x8(zz: &[u8; 64]) -> [u8; 64] {
    let mut raster = [16_u8; 64];
    for (i, &pos) in ZIGZAG_8X8.iter().enumerate() {
        raster[pos] = zz[i];
    }
    raster
}

fn invalid(msg: impl Into<String>) -> CodecError {
    CodecError::InvalidBitstream(msg.into())
}

fn unsupported(msg: impl Into<String>) -> CodecError {
    CodecError::UnsupportedProfile(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Annex B / avcC NAL framing
// ---------------------------------------------------------------------------------------------

fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// Splits an Annex B byte stream into individual raw NAL unit slices (each starting at the
/// 1-byte NAL header, excluding the 3- or 4-byte start code and retaining emulation prevention
/// bytes).
pub(crate) fn split_annexb_nals(data: &[u8]) -> Result<Vec<&[u8]>, CodecError> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0_usize;
    while i + 2 < data.len() {
        if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            if starts.len() >= MAX_NALS_PER_PACKET {
                return Err(invalid("packet exceeds maximum Annex B NAL unit count"));
            }
            starts.push((i, i + 4));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if starts.len() >= MAX_NALS_PER_PACKET {
                return Err(invalid("packet exceeds maximum Annex B NAL unit count"));
            }
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].1;
        let mut nal_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        // Trim trailing zero padding bytes that may precede a 3-byte start code.
        while nal_end > nal_start && data[nal_end - 1] == 0 {
            nal_end -= 1;
        }
        if nal_start < nal_end {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    Ok(nals)
}

/// Checks whether `data` is an exact sequence of `nal_len`-byte big-endian length-prefixed NALs.
pub(crate) fn walks_length_prefixed(data: &[u8], nal_len: usize) -> bool {
    if !(1..=4).contains(&nal_len) || data.is_empty() {
        return false;
    }
    let mut pos = 0_usize;
    let mut count = 0_usize;
    while pos < data.len() {
        if count >= MAX_NALS_PER_PACKET {
            return false;
        }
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
        count += 1;
    }
    true
}

/// Splits a length-prefixed (`avcC`) packet into raw NAL unit slices.
pub(crate) fn split_length_prefixed_nals(
    data: &[u8],
    nal_len: usize,
) -> Result<Vec<&[u8]>, CodecError> {
    if !(1..=4).contains(&nal_len) {
        return Err(invalid("invalid avcC NAL length size"));
    }
    let mut nals = Vec::new();
    let mut pos = 0_usize;
    while pos < data.len() {
        if nals.len() >= MAX_NALS_PER_PACKET {
            return Err(invalid("packet exceeds maximum avcC NAL unit count"));
        }
        let hdr = data
            .get(pos..pos + nal_len)
            .ok_or_else(|| invalid("truncated avcC NAL length prefix"))?;
        let len = hdr
            .iter()
            .fold(0_usize, |acc, &b| (acc << 8) | usize::from(b));
        pos += nal_len;
        let nal = data
            .get(pos..pos + len)
            .ok_or_else(|| invalid("avcC NAL length prefix exceeds packet size"))?;
        if !nal.is_empty() {
            nals.push(nal);
        }
        pos += len;
    }
    Ok(nals)
}

/// Parsed out-of-band extradata (`avcC` or Annex B parameter sets).
#[derive(Debug, Clone)]
pub(crate) struct H264Extradata {
    /// Out-of-band raw NAL units (typically SPS and PPS).
    pub param_nals: Vec<Vec<u8>>,
    /// `Some(1..=4)` when extradata was an ISO/IEC 14496-15 `avcC` record.
    pub nal_length_size: Option<usize>,
}

impl H264Extradata {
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
        // ISO/IEC 14496-15 `AVCDecoderConfigurationRecord`
        if extradata.len() < 7 || extradata[0] != 1 {
            return Err(invalid("malformed avcC extradata record"));
        }
        let nal_length_size = usize::from(extradata[4] & 0x03) + 1;
        let mut pos = 5_usize;
        let num_sps = usize::from(extradata[pos] & 0x1F);
        pos += 1;
        let mut param_nals = Vec::new();
        for _ in 0..num_sps {
            let len_bytes = extradata
                .get(pos..pos + 2)
                .ok_or_else(|| invalid("truncated avcC SPS length"))?;
            let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
            pos += 2;
            let nal = extradata
                .get(pos..pos + len)
                .ok_or_else(|| invalid("truncated avcC SPS payload"))?;
            if len == 0 {
                return Err(invalid("empty SPS in avcC record"));
            }
            param_nals.push(nal.to_vec());
            pos += len;
        }
        let num_pps = usize::from(
            *extradata
                .get(pos)
                .ok_or_else(|| invalid("avcC record missing PPS count"))?,
        );
        pos += 1;
        for _ in 0..num_pps {
            let len_bytes = extradata
                .get(pos..pos + 2)
                .ok_or_else(|| invalid("truncated avcC PPS length"))?;
            let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
            pos += 2;
            let nal = extradata
                .get(pos..pos + len)
                .ok_or_else(|| invalid("truncated avcC PPS payload"))?;
            if len == 0 {
                return Err(invalid("empty PPS in avcC record"));
            }
            param_nals.push(nal.to_vec());
            pos += len;
        }
        Ok(Self {
            param_nals,
            nal_length_size: Some(nal_length_size),
        })
    }

    /// Splits an incoming packet according to the extradata framing (handling length prefixes
    /// that resemble Annex B start codes like `00 00 01 XX`, while also allowing genuine Annex B
    /// packets when demuxed with `DemuxerOptions::annexb()`).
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
        // Fallback: check if start code appears slightly inside (e.g. leading zero padding).
        let nals = split_annexb_nals(data)?;
        if !nals.is_empty() {
            return Ok(nals);
        }
        Err(invalid(
            "packet contains neither Annex B start codes nor valid avcC length-prefixed NALs",
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// Emulation prevention stripping & bounded Exp-Golomb bit reader
// ---------------------------------------------------------------------------------------------

/// Removes H.264 `0x00 0x00 0x03` emulation prevention bytes from `nal_body` (bytes AFTER the
/// 1-byte NAL header), capping output to `max_bytes`.
pub(crate) fn strip_epb_bounded(nal_body: &[u8], max_bytes: usize) -> Vec<u8> {
    let cap = nal_body.len().min(max_bytes);
    let mut out = Vec::with_capacity(cap);
    let mut zeros = 0_usize;
    for &b in nal_body {
        if out.len() >= max_bytes {
            break;
        }
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

pub(crate) struct RbspReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    total_bits: usize,
}

impl<'a> RbspReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit_pos: 0,
            total_bits: data.len().saturating_mul(8),
        }
    }

    pub(crate) const fn bits_consumed(&self) -> usize {
        self.bit_pos
    }

    pub(crate) fn read_bit(&mut self) -> Result<u8, CodecError> {
        if self.bit_pos >= self.total_bits {
            return Err(invalid("unexpected EOF in H.264 RBSP"));
        }
        let byte = self.data[self.bit_pos >> 3];
        let shift = 7 - (self.bit_pos & 7);
        self.bit_pos += 1;
        Ok((byte >> shift) & 1)
    }

    pub(crate) fn read_flag(&mut self) -> Result<bool, CodecError> {
        Ok(self.read_bit()? != 0)
    }

    pub(crate) fn read_bits(&mut self, count: u32) -> Result<u32, CodecError> {
        if count > 32 {
            return Err(invalid("bit read width exceeds 32"));
        }
        let count_usize = count as usize;
        if self.bit_pos.saturating_add(count_usize) > self.total_bits {
            return Err(invalid("unexpected EOF reading H.264 fixed-width field"));
        }
        let mut val = 0_u32;
        for _ in 0..count {
            let b = self.read_bit()?;
            val = (val << 1) | u32::from(b);
        }
        Ok(val)
    }

    pub(crate) fn read_ue(&mut self) -> Result<u32, CodecError> {
        let mut zeros = 0_u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(invalid(
                    "H.264 Exp-Golomb ue(v) overflow (>31 leading zeros)",
                ));
            }
        }
        if zeros == 0 {
            return Ok(0);
        }
        let tail = self.read_bits(zeros)?;
        let base = 1_u32
            .checked_shl(zeros)
            .ok_or_else(|| invalid("H.264 Exp-Golomb shift overflow"))?
            - 1;
        base.checked_add(tail)
            .ok_or_else(|| invalid("H.264 Exp-Golomb ue(v) arithmetic overflow"))
    }

    pub(crate) fn read_se(&mut self) -> Result<i32, CodecError> {
        let ue = self.read_ue()?;
        let mag = ue.div_ceil(2);
        let mag_i32 =
            i32::try_from(mag).map_err(|_| invalid("H.264 Exp-Golomb se(v) out of i32 range"))?;
        if ue & 1 == 1 {
            Ok(mag_i32)
        } else {
            mag_i32
                .checked_neg()
                .ok_or_else(|| invalid("H.264 Exp-Golomb se(v) negation overflow"))
        }
    }

    /// ITU-T H.264 7.2 `more_rbsp_data()`: returns `true` when there are more syntax bits
    /// before the RBSP trailing stop bit (`1` followed by zero bits to the end of `data`).
    pub(crate) fn more_rbsp_data(&self) -> bool {
        if self.bit_pos >= self.total_bits {
            return false;
        }
        // Find the last non-zero byte in `self.data`.
        let mut last_nz = self.data.len();
        while last_nz > 0 && self.data[last_nz - 1] == 0 {
            last_nz -= 1;
        }
        if last_nz == 0 {
            return false;
        }
        let byte = self.data[last_nz - 1];
        let trailing_zeros = byte.trailing_zeros() as usize;
        // Bit index of the rbsp_stop_one_bit.
        let stop_bit_pos = (last_nz - 1) * 8 + (7 - trailing_zeros);
        self.bit_pos < stop_bit_pos
    }
}

// ---------------------------------------------------------------------------------------------
// Scaling list parser (ITU-T H.264 7.3.2.1.1.1)
// ---------------------------------------------------------------------------------------------

fn parse_scaling_list<const N: usize>(
    br: &mut RbspReader<'_>,
) -> Result<Option<[u8; N]>, CodecError> {
    let mut list = [0_u8; N];
    let mut last_scale = 8_i32;
    let mut next_scale = 8_i32;
    for (j, slot) in list.iter_mut().enumerate() {
        if next_scale != 0 {
            let delta = br.read_se()?;
            if !(-128..=127).contains(&delta) {
                return Err(invalid("H.264 delta_scale out of range [-128, 127]"));
            }
            next_scale = (last_scale + delta + 256) % 256;
            if j == 0 && next_scale == 0 {
                // `useDefaultScalingMatrixFlag = 1`
                return Ok(None);
            }
        }
        let val = if next_scale == 0 {
            last_scale
        } else {
            next_scale
        };
        *slot = val as u8;
        last_scale = val;
    }
    Ok(Some(list))
}

/// Resolved 4x4 and 8x8 scaling matrices in raster scan order (ready for `VAIQMatrixBufferH264`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScalingMatrices {
    pub list_4x4: [[u8; 16]; 6],
    pub list_8x8: [[u8; 64]; 2],
}

impl ScalingMatrices {
    pub(crate) fn flat() -> Self {
        Self {
            list_4x4: [[16_u8; 16]; 6],
            list_8x8: [[16_u8; 64]; 2],
        }
    }
}

fn parse_scaling_matrices(
    br: &mut RbspReader<'_>,
    count: usize,
    sps_fallback: Option<&ScalingMatrices>,
) -> Result<ScalingMatrices, CodecError> {
    let mut out = sps_fallback.cloned().unwrap_or_else(ScalingMatrices::flat);

    for i in 0..count {
        let present = br.read_flag()?;
        if !present {
            // H.264 Table 7-2 fallback rule A (when SPS) or B (when PPS).
            match sps_fallback {
                None => {
                    // Fallback rule A (SPS):
                    match i {
                        0 => out.list_4x4[0] = zigzag_to_raster_4x4(&DEFAULT_4X4_INTRA_ZZ),
                        1 => out.list_4x4[1] = out.list_4x4[0],
                        2 => out.list_4x4[2] = out.list_4x4[1],
                        3 => out.list_4x4[3] = zigzag_to_raster_4x4(&DEFAULT_4X4_INTER_ZZ),
                        4 => out.list_4x4[4] = out.list_4x4[3],
                        5 => out.list_4x4[5] = out.list_4x4[4],
                        6 => out.list_8x8[0] = zigzag_to_raster_8x8(&DEFAULT_8X8_INTRA_ZZ),
                        7 => out.list_8x8[1] = zigzag_to_raster_8x8(&DEFAULT_8X8_INTER_ZZ),
                        _ => {}
                    }
                }
                Some(sps) => {
                    // Fallback rule B (PPS inherits from SPS):
                    match i {
                        0 => out.list_4x4[0] = sps.list_4x4[0],
                        1 => out.list_4x4[1] = out.list_4x4[0],
                        2 => out.list_4x4[2] = out.list_4x4[1],
                        3 => out.list_4x4[3] = sps.list_4x4[3],
                        4 => out.list_4x4[4] = out.list_4x4[3],
                        5 => out.list_4x4[5] = out.list_4x4[4],
                        6 => out.list_8x8[0] = sps.list_8x8[0],
                        7 => out.list_8x8[1] = sps.list_8x8[1],
                        _ => {}
                    }
                }
            }
            continue;
        }
        if i < 6 {
            let parsed = parse_scaling_list::<16>(br)?;
            out.list_4x4[i] = match parsed {
                Some(zz) => zigzag_to_raster_4x4(&zz),
                None => {
                    if i < 3 {
                        zigzag_to_raster_4x4(&DEFAULT_4X4_INTRA_ZZ)
                    } else {
                        zigzag_to_raster_4x4(&DEFAULT_4X4_INTER_ZZ)
                    }
                }
            };
        } else {
            let parsed = parse_scaling_list::<64>(br)?;
            if i < 8 {
                out.list_8x8[i - 6] = match parsed {
                    Some(zz) => zigzag_to_raster_8x8(&zz),
                    None => {
                        if i == 6 {
                            zigzag_to_raster_8x8(&DEFAULT_8X8_INTRA_ZZ)
                        } else {
                            zigzag_to_raster_8x8(&DEFAULT_8X8_INTER_ZZ)
                        }
                    }
                };
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// SPS (NAL unit type 7)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sps {
    pub profile_idc: u8,
    pub constraint_set_flags: u8,
    pub level_idc: u8,
    pub sps_id: u8,
    pub chroma_format_idc: u8,
    pub separate_colour_plane_flag: bool,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub seq_scaling_matrix_present_flag: bool,
    pub scaling_matrices: ScalingMatrices,
    pub log2_max_frame_num_minus4: u8,
    pub pic_order_cnt_type: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub delta_pic_order_always_zero_flag: bool,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: Vec<i32>,
    pub max_num_ref_frames: u8,
    pub gaps_in_frame_num_value_allowed_flag: bool,
    pub pic_width_in_mbs_minus1: u16,
    pub pic_height_in_map_units_minus1: u16,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub coded_width: u32,
    pub coded_height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub max_num_reorder_frames: Option<u8>,
}

impl Sps {
    /// Parses an H.264 SPS NAL unit (starting at the 1-byte NAL header).
    pub(crate) fn parse(nal: &[u8]) -> Result<Self, CodecError> {
        if nal.len() < 4 {
            return Err(invalid("SPS NAL shorter than 4 bytes"));
        }
        if nal[0] & 0x80 != 0 || (nal[0] & 0x1F) != 7 {
            return Err(invalid("unexpected NAL header for SPS"));
        }
        let rbsp = strip_epb_bounded(&nal[1..], MAX_PARAM_SET_RBSP_BYTES);
        if rbsp.len() < 3 {
            return Err(invalid("SPS RBSP truncated before profile/level"));
        }
        let profile_idc = rbsp[0];
        let constraint_set_flags = rbsp[1];
        let level_idc = rbsp[2];

        let mut br = RbspReader::new(&rbsp[3..]);
        let sps_id_u32 = br.read_ue()?;
        if sps_id_u32 > 31 {
            return Err(invalid(format!("SPS id {sps_id_u32} out of range 0..=31")));
        }
        let sps_id = sps_id_u32 as u8;

        let mut chroma_format_idc = 1_u8;
        let mut separate_colour_plane_flag = false;
        let mut bit_depth_luma_minus8 = 0_u8;
        let mut bit_depth_chroma_minus8 = 0_u8;
        let mut seq_scaling_matrix_present_flag = false;
        let mut scaling_matrices = ScalingMatrices::flat();

        if matches!(
            profile_idc,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            let cf = br.read_ue()?;
            if cf > 3 {
                return Err(invalid(format!("invalid chroma_format_idc {cf}")));
            }
            chroma_format_idc = cf as u8;
            if chroma_format_idc == 3 {
                separate_colour_plane_flag = br.read_flag()?;
            }
            let bdl = br.read_ue()?;
            let bdc = br.read_ue()?;
            if bdl > 6 || bdc > 6 {
                return Err(invalid("H.264 bit_depth_*_minus8 out of range 0..=6"));
            }
            bit_depth_luma_minus8 = bdl as u8;
            bit_depth_chroma_minus8 = bdc as u8;
            let _qpprime_y_zero_transform_bypass_flag = br.read_flag()?;
            seq_scaling_matrix_present_flag = br.read_flag()?;
            if seq_scaling_matrix_present_flag {
                let count = if chroma_format_idc != 3 { 8 } else { 12 };
                scaling_matrices = parse_scaling_matrices(&mut br, count, None)?;
            }
        }

        let log2_max_frame_num_minus4_u32 = br.read_ue()?;
        if log2_max_frame_num_minus4_u32 > 12 {
            return Err(invalid("log2_max_frame_num_minus4 out of range 0..=12"));
        }
        let log2_max_frame_num_minus4 = log2_max_frame_num_minus4_u32 as u8;

        let poc_type_u32 = br.read_ue()?;
        if poc_type_u32 > 2 {
            return Err(invalid("pic_order_cnt_type out of range 0..=2"));
        }
        let pic_order_cnt_type = poc_type_u32 as u8;

        let mut log2_max_pic_order_cnt_lsb_minus4 = 0_u8;
        let mut delta_pic_order_always_zero_flag = false;
        let mut offset_for_non_ref_pic = 0_i32;
        let mut offset_for_top_to_bottom_field = 0_i32;
        let mut offset_for_ref_frame = Vec::new();

        if pic_order_cnt_type == 0 {
            let l = br.read_ue()?;
            if l > 12 {
                return Err(invalid(
                    "log2_max_pic_order_cnt_lsb_minus4 out of range 0..=12",
                ));
            }
            log2_max_pic_order_cnt_lsb_minus4 = l as u8;
        } else if pic_order_cnt_type == 1 {
            delta_pic_order_always_zero_flag = br.read_flag()?;
            offset_for_non_ref_pic = br.read_se()?;
            offset_for_top_to_bottom_field = br.read_se()?;
            let cycle_len = br.read_ue()?;
            if cycle_len > 255 {
                return Err(invalid(
                    "num_ref_frames_in_pic_order_cnt_cycle out of range 0..=255",
                ));
            }
            offset_for_ref_frame.reserve(cycle_len as usize);
            for _ in 0..cycle_len {
                offset_for_ref_frame.push(br.read_se()?);
            }
        }

        let max_num_ref_frames_u32 = br.read_ue()?;
        if max_num_ref_frames_u32 > MAX_DPB_FRAMES as u32 {
            return Err(invalid(format!(
                "max_num_ref_frames {max_num_ref_frames_u32} exceeds 16"
            )));
        }
        let max_num_ref_frames = max_num_ref_frames_u32 as u8;
        let gaps_in_frame_num_value_allowed_flag = br.read_flag()?;

        let width_mbs_minus1_u32 = br.read_ue()?;
        let height_map_units_minus1_u32 = br.read_ue()?;
        let pic_width_in_mbs_minus1 = u16::try_from(width_mbs_minus1_u32)
            .map_err(|_| invalid("pic_width_in_mbs_minus1 overflows u16"))?;
        let pic_height_in_map_units_minus1 = u16::try_from(height_map_units_minus1_u32)
            .map_err(|_| invalid("pic_height_in_map_units_minus1 overflows u16"))?;

        let frame_mbs_only_flag = br.read_flag()?;
        let mb_adaptive_frame_field_flag = if frame_mbs_only_flag {
            false
        } else {
            br.read_flag()?
        };
        let direct_8x8_inference_flag = br.read_flag()?;
        let frame_cropping_flag = br.read_flag()?;

        let frame_mbs_mult = if frame_mbs_only_flag { 1_u32 } else { 2_u32 };
        let coded_width = u32::from(pic_width_in_mbs_minus1)
            .checked_add(1)
            .and_then(|v| v.checked_mul(16))
            .ok_or_else(|| invalid("SPS coded width overflow"))?;
        let coded_height = u32::from(pic_height_in_map_units_minus1)
            .checked_add(1)
            .and_then(|v| v.checked_mul(frame_mbs_mult))
            .and_then(|v| v.checked_mul(16))
            .ok_or_else(|| invalid("SPS coded height overflow"))?;

        let mut display_width = coded_width;
        let mut display_height = coded_height;
        let mut crop_left = 0_u32;
        let mut crop_top = 0_u32;

        if frame_cropping_flag {
            let left = br.read_ue()?;
            let right = br.read_ue()?;
            let top = br.read_ue()?;
            let bottom = br.read_ue()?;
            let chroma_array_type = if separate_colour_plane_flag {
                0
            } else {
                chroma_format_idc
            };
            let (crop_unit_x, crop_unit_y) = match chroma_array_type {
                0 => (1_u32, frame_mbs_mult),
                1 => (2_u32, 2_u32 * frame_mbs_mult),
                2 => (2_u32, frame_mbs_mult),
                3 => (1_u32, frame_mbs_mult),
                _ => return Err(invalid("invalid chroma_array_type")),
            };
            crop_left = left
                .checked_mul(crop_unit_x)
                .ok_or_else(|| invalid("SPS crop_left overflow"))?;
            let crop_right = right
                .checked_mul(crop_unit_x)
                .ok_or_else(|| invalid("SPS crop_right overflow"))?;
            crop_top = top
                .checked_mul(crop_unit_y)
                .ok_or_else(|| invalid("SPS crop_top overflow"))?;
            let crop_bottom = bottom
                .checked_mul(crop_unit_y)
                .ok_or_else(|| invalid("SPS crop_bottom overflow"))?;

            display_width = coded_width
                .checked_sub(
                    crop_left
                        .checked_add(crop_right)
                        .ok_or_else(|| invalid("SPS horizontal crop overflow"))?,
                )
                .ok_or_else(|| invalid("SPS horizontal crop exceeds coded width"))?;
            display_height = coded_height
                .checked_sub(
                    crop_top
                        .checked_add(crop_bottom)
                        .ok_or_else(|| invalid("SPS vertical crop overflow"))?,
                )
                .ok_or_else(|| invalid("SPS vertical crop exceeds coded height"))?;
        }

        if display_width == 0 || display_height == 0 {
            return Err(invalid("SPS cropped display dimensions are zero"));
        }

        // Best-effort VUI parse to discover `max_num_reorder_frames` when present.
        let max_num_reorder_frames = br
            .read_flag()
            .ok()
            .filter(|&vui_present| vui_present)
            .and_then(|_| parse_vui_reorder_frames(&mut br));

        Ok(Self {
            profile_idc,
            constraint_set_flags,
            level_idc,
            sps_id,
            chroma_format_idc,
            separate_colour_plane_flag,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            seq_scaling_matrix_present_flag,
            scaling_matrices,
            log2_max_frame_num_minus4,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb_minus4,
            delta_pic_order_always_zero_flag,
            offset_for_non_ref_pic,
            offset_for_top_to_bottom_field,
            offset_for_ref_frame,
            max_num_ref_frames,
            gaps_in_frame_num_value_allowed_flag,
            pic_width_in_mbs_minus1,
            pic_height_in_map_units_minus1,
            frame_mbs_only_flag,
            mb_adaptive_frame_field_flag,
            direct_8x8_inference_flag,
            coded_width,
            coded_height,
            display_width,
            display_height,
            crop_left,
            crop_top,
            max_num_reorder_frames,
        })
    }

    /// `picture_height_in_mbs_minus1` expected by `VAPictureParameterBufferH264` (always frame
    /// height in macroblocks minus 1).
    pub(crate) fn picture_height_in_mbs_minus1(&self) -> Result<u16, CodecError> {
        let mbs = self.coded_height / 16;
        if mbs == 0 {
            return Err(invalid("zero coded height in macroblocks"));
        }
        u16::try_from(mbs - 1).map_err(|_| invalid("picture_height_in_mbs_minus1 overflows u16"))
    }

    pub(crate) fn max_frame_num(&self) -> u32 {
        1_u32 << (u32::from(self.log2_max_frame_num_minus4) + 4)
    }

    pub(crate) fn max_pic_order_cnt_lsb(&self) -> i32 {
        1_i32 << (u32::from(self.log2_max_pic_order_cnt_lsb_minus4) + 4)
    }

    /// Effective frame reorder depth for display output ordering.
    pub(crate) fn reorder_depth(&self) -> usize {
        if let Some(r) = self.max_num_reorder_frames {
            return usize::from(r).min(MAX_DPB_FRAMES);
        }
        // Baseline / Constrained Baseline / POC type 2 streams never reorder frames.
        if self.profile_idc == 66
            || (self.constraint_set_flags & 0x40) != 0
            || self.pic_order_cnt_type == 2
        {
            return 0;
        }
        usize::from(self.max_num_ref_frames).min(MAX_DPB_FRAMES)
    }
}

fn skip_hrd_parameters(br: &mut RbspReader<'_>) -> Option<()> {
    let cpb_cnt_minus1 = br.read_ue().ok()?;
    if cpb_cnt_minus1 > 31 {
        return None;
    }
    let _ = br.read_bits(4).ok()?; // bit_rate_scale
    let _ = br.read_bits(4).ok()?; // cpb_size_scale
    for _ in 0..=cpb_cnt_minus1 {
        let _ = br.read_ue().ok()?; // bit_rate_value_minus1
        let _ = br.read_ue().ok()?; // cpb_size_value_minus1
        let _ = br.read_flag().ok()?; // cbr_flag
    }
    let _ = br.read_bits(5).ok()?; // initial_cpb_removal_delay_length_minus1
    let _ = br.read_bits(5).ok()?; // cpb_removal_delay_length_minus1
    let _ = br.read_bits(5).ok()?; // dpb_output_delay_length_minus1
    let _ = br.read_bits(5).ok()?; // time_offset_length
    Some(())
}

fn parse_vui_reorder_frames(br: &mut RbspReader<'_>) -> Option<u8> {
    if br.read_flag().ok()? {
        let aspect_ratio_idc = br.read_bits(8).ok()?;
        if aspect_ratio_idc == 255 {
            let _ = br.read_bits(32).ok()?;
        }
    }
    if br.read_flag().ok()? {
        let _ = br.read_flag().ok()?;
    }
    if br.read_flag().ok()? {
        let _ = br.read_bits(4).ok()?;
        if br.read_flag().ok()? {
            let _ = br.read_bits(24).ok()?;
        }
    }
    if br.read_flag().ok()? {
        let _ = br.read_ue().ok()?;
        let _ = br.read_ue().ok()?;
    }
    if br.read_flag().ok()? {
        let _ = br.read_bits(32).ok()?;
        let _ = br.read_bits(32).ok()?;
        let _ = br.read_flag().ok()?;
    }
    let nal_hrd = br.read_flag().ok()?;
    if nal_hrd {
        skip_hrd_parameters(br)?;
    }
    let vcl_hrd = br.read_flag().ok()?;
    if vcl_hrd {
        skip_hrd_parameters(br)?;
    }
    if nal_hrd || vcl_hrd {
        let _ = br.read_flag().ok()?;
    }
    let _ = br.read_flag().ok()?; // pic_struct_present_flag
    if br.read_flag().ok()? {
        let _ = br.read_flag().ok()?; // motion_vectors_over_pic_boundaries_flag
        let _ = br.read_ue().ok()?; // max_bytes_per_pic_denom
        let _ = br.read_ue().ok()?; // max_bits_per_mb_denom
        let _ = br.read_ue().ok()?; // log2_max_mv_length_horizontal
        let _ = br.read_ue().ok()?; // log2_max_mv_length_vertical
        let max_num_reorder_frames = br.read_ue().ok()?;
        let _ = br.read_ue().ok()?; // max_dec_frame_buffering
        return u8::try_from(max_num_reorder_frames.min(MAX_DPB_FRAMES as u32)).ok();
    }
    None
}

// ---------------------------------------------------------------------------------------------
// PPS (NAL unit type 8)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pps {
    pub pps_id: u8,
    pub sps_id: u8,
    pub entropy_coding_mode_flag: bool,
    pub bottom_field_pic_order_in_frame_present_flag: bool,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u8,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub deblocking_filter_control_present_flag: bool,
    pub constrained_intra_pred_flag: bool,
    pub redundant_pic_cnt_present_flag: bool,
    pub transform_8x8_mode_flag: bool,
    pub pic_scaling_matrix_present_flag: bool,
    pub scaling_matrices: Option<ScalingMatrices>,
    pub second_chroma_qp_index_offset: i8,
}

impl Pps {
    /// Parses an H.264 PPS NAL unit (starting at the 1-byte NAL header), consulting `sps_table`
    /// if a picture scaling matrix needs SPS fallback values.
    pub(crate) fn parse(nal: &[u8], sps_table: &[Option<Sps>; 32]) -> Result<Self, CodecError> {
        if nal.len() < 2 {
            return Err(invalid("PPS NAL shorter than 2 bytes"));
        }
        if nal[0] & 0x80 != 0 || (nal[0] & 0x1F) != 8 {
            return Err(invalid("unexpected NAL header for PPS"));
        }
        let rbsp = strip_epb_bounded(&nal[1..], MAX_PARAM_SET_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let pps_id_u32 = br.read_ue()?;
        if pps_id_u32 > 255 {
            return Err(invalid(format!("PPS id {pps_id_u32} out of range 0..=255")));
        }
        let pps_id = pps_id_u32 as u8;

        let sps_id_u32 = br.read_ue()?;
        if sps_id_u32 > 31 {
            return Err(invalid(format!(
                "PPS references SPS id {sps_id_u32} out of range 0..=31"
            )));
        }
        let sps_id = sps_id_u32 as u8;

        let entropy_coding_mode_flag = br.read_flag()?;
        let bottom_field_pic_order_in_frame_present_flag = br.read_flag()?;
        let num_slice_groups_minus1 = br.read_ue()?;
        if num_slice_groups_minus1 != 0 {
            return Err(unsupported(
                "H.264 FMO (num_slice_groups_minus1 > 0) is not supported by VA-API",
            ));
        }

        let num_ref_l0 = br.read_ue()?;
        let num_ref_l1 = br.read_ue()?;
        if num_ref_l0 > 31 || num_ref_l1 > 31 {
            return Err(invalid("PPS num_ref_idx_default_active_minus1 exceeds 31"));
        }
        let weighted_pred_flag = br.read_flag()?;
        let weighted_bipred_idc = br.read_bits(2)? as u8;
        if weighted_bipred_idc > 2 {
            return Err(invalid("PPS weighted_bipred_idc out of range 0..=2"));
        }

        let pic_init_qp_minus26 = i8::try_from(br.read_se()?)
            .map_err(|_| invalid("PPS pic_init_qp_minus26 out of i8 range"))?;
        let pic_init_qs_minus26 = i8::try_from(br.read_se()?)
            .map_err(|_| invalid("PPS pic_init_qs_minus26 out of i8 range"))?;
        let chroma_qp_index_offset = i8::try_from(br.read_se()?)
            .map_err(|_| invalid("PPS chroma_qp_index_offset out of i8 range"))?;
        if !(-12..=12).contains(&chroma_qp_index_offset) {
            return Err(invalid("PPS chroma_qp_index_offset out of range -12..=12"));
        }

        let deblocking_filter_control_present_flag = br.read_flag()?;
        let constrained_intra_pred_flag = br.read_flag()?;
        let redundant_pic_cnt_present_flag = br.read_flag()?;

        let mut transform_8x8_mode_flag = false;
        let mut pic_scaling_matrix_present_flag = false;
        let mut scaling_matrices = None;
        let mut second_chroma_qp_index_offset = chroma_qp_index_offset;

        if br.more_rbsp_data() {
            transform_8x8_mode_flag = br.read_flag()?;
            pic_scaling_matrix_present_flag = br.read_flag()?;
            if pic_scaling_matrix_present_flag {
                let sps = sps_table[usize::from(sps_id)].as_ref();
                let chroma_fmt = sps.map_or(1, |s| s.chroma_format_idc);
                let count = 6 + if transform_8x8_mode_flag {
                    if chroma_fmt != 3 { 2 } else { 6 }
                } else {
                    0
                };
                let sps_fallback = sps
                    .filter(|s| s.seq_scaling_matrix_present_flag)
                    .map(|s| &s.scaling_matrices);
                scaling_matrices = Some(parse_scaling_matrices(&mut br, count, sps_fallback)?);
            }
            let second_qp = i8::try_from(br.read_se()?)
                .map_err(|_| invalid("PPS second_chroma_qp_index_offset out of i8 range"))?;
            if !(-12..=12).contains(&second_qp) {
                return Err(invalid(
                    "PPS second_chroma_qp_index_offset out of range -12..=12",
                ));
            }
            second_chroma_qp_index_offset = second_qp;
        }

        Ok(Self {
            pps_id,
            sps_id,
            entropy_coding_mode_flag,
            bottom_field_pic_order_in_frame_present_flag,
            num_ref_idx_l0_default_active_minus1: num_ref_l0 as u8,
            num_ref_idx_l1_default_active_minus1: num_ref_l1 as u8,
            weighted_pred_flag,
            weighted_bipred_idc,
            pic_init_qp_minus26,
            pic_init_qs_minus26,
            chroma_qp_index_offset,
            deblocking_filter_control_present_flag,
            constrained_intra_pred_flag,
            redundant_pic_cnt_present_flag,
            transform_8x8_mode_flag,
            pic_scaling_matrix_present_flag,
            scaling_matrices,
            second_chroma_qp_index_offset,
        })
    }

    /// Returns the effective scaling matrices for this PPS + SPS pair.
    pub(crate) fn effective_scaling_matrices<'a>(&'a self, sps: &'a Sps) -> &'a ScalingMatrices {
        self.scaling_matrices
            .as_ref()
            .unwrap_or(&sps.scaling_matrices)
    }
}

// ---------------------------------------------------------------------------------------------
// Slice header (NAL unit types 1..=5)
// ---------------------------------------------------------------------------------------------

pub(crate) const SLICE_TYPE_P: u8 = 0;
pub(crate) const SLICE_TYPE_B: u8 = 1;
pub(crate) const SLICE_TYPE_I: u8 = 2;
pub(crate) const SLICE_TYPE_SP: u8 = 3;
pub(crate) const SLICE_TYPE_SI: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefPicListMod {
    ShortTermSub(u32), // abs_diff_pic_num_minus1
    ShortTermAdd(u32), // abs_diff_pic_num_minus1
    LongTerm(u32),     // long_term_pic_num
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MmcoOp {
    /// 1: Mark short-term reference picture as unused for reference (`difference_of_pic_nums_minus1`).
    UnmarkShortTerm(u32),
    /// 2: Mark long-term reference picture as unused for reference (`long_term_pic_num`).
    UnmarkLongTerm(u32),
    /// 3: Assign long-term frame index to a short-term picture.
    ShortToLong {
        diff_pic_num_minus1: u32,
        long_term_frame_idx: u32,
    },
    /// 4: Specify `max_long_term_frame_idx_plus1`.
    SetMaxLongTermIdx(u32),
    /// 5: Mark all reference pictures as unused for reference and reset frame_num/POC.
    ResetAll,
    /// 6: Mark current picture as long-term reference with `long_term_frame_idx`.
    CurrentAsLongTerm(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PredWeightTable {
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; MAX_REF_LIST_LEN],
    pub luma_offset_l0: [i16; MAX_REF_LIST_LEN],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; MAX_REF_LIST_LEN],
    pub chroma_offset_l0: [[i16; 2]; MAX_REF_LIST_LEN],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; MAX_REF_LIST_LEN],
    pub luma_offset_l1: [i16; MAX_REF_LIST_LEN],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; MAX_REF_LIST_LEN],
    pub chroma_offset_l1: [[i16; 2]; MAX_REF_LIST_LEN],
}

impl Default for PredWeightTable {
    fn default() -> Self {
        Self {
            luma_log2_weight_denom: 0,
            chroma_log2_weight_denom: 0,
            luma_weight_l0_flag: 0,
            luma_weight_l0: [0; MAX_REF_LIST_LEN],
            luma_offset_l0: [0; MAX_REF_LIST_LEN],
            chroma_weight_l0_flag: 0,
            chroma_weight_l0: [[0; 2]; MAX_REF_LIST_LEN],
            chroma_offset_l0: [[0; 2]; MAX_REF_LIST_LEN],
            luma_weight_l1_flag: 0,
            luma_weight_l1: [0; MAX_REF_LIST_LEN],
            luma_offset_l1: [0; MAX_REF_LIST_LEN],
            chroma_weight_l1_flag: 0,
            chroma_weight_l1: [[0; 2]; MAX_REF_LIST_LEN],
            chroma_offset_l1: [[0; 2]; MAX_REF_LIST_LEN],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SliceHeader {
    pub nal_ref_idc: u8,
    pub nal_unit_type: u8,
    pub is_idr: bool,
    pub first_mb_in_slice: u16,
    pub slice_type: u8,
    pub pps_id: u8,
    pub sps_id: u8,
    pub frame_num: u16,
    pub field_pic_flag: bool,
    pub bottom_field_flag: bool,
    pub idr_pic_id: u32,
    pub pic_order_cnt_lsb: u32,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub redundant_pic_cnt: u32,
    pub direct_spatial_mv_pred_flag: bool,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list_mod_l0: Vec<RefPicListMod>,
    pub ref_pic_list_mod_l1: Vec<RefPicListMod>,
    pub pred_weight: PredWeightTable,
    pub no_output_of_prior_pics_flag: bool,
    pub long_term_reference_flag: bool,
    pub adaptive_ref_pic_marking_mode_flag: bool,
    pub mmco_ops: Vec<MmcoOp>,
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    /// Bit offset from start of NAL unit (including the 1-byte NAL header) to `slice_data()`,
    /// after emulation prevention removal (exact VA-API `slice_data_bit_offset` contract).
    pub slice_data_bit_offset: u16,
}

impl SliceHeader {
    pub(crate) fn parse(
        nal: &[u8],
        sps_table: &[Option<Sps>; 32],
        pps_table: &[Option<Pps>; 256],
    ) -> Result<Self, CodecError> {
        if nal.len() < 2 {
            return Err(invalid("slice NAL shorter than 2 bytes"));
        }
        if nal[0] & 0x80 != 0 {
            return Err(invalid("slice NAL forbidden_zero_bit is non-zero"));
        }
        let nal_ref_idc = (nal[0] >> 5) & 0x03;
        let nal_unit_type = nal[0] & 0x1F;
        if !(1..=5).contains(&nal_unit_type) {
            return Err(invalid(format!(
                "unexpected NAL unit type {nal_unit_type} for slice"
            )));
        }
        let is_idr = nal_unit_type == 5;

        let rbsp = strip_epb_bounded(&nal[1..], MAX_SLICE_HEADER_RBSP_BYTES);
        let mut br = RbspReader::new(&rbsp);

        let first_mb_u32 = br.read_ue()?;
        let first_mb_in_slice =
            u16::try_from(first_mb_u32).map_err(|_| invalid("first_mb_in_slice overflows u16"))?;

        let raw_slice_type = br.read_ue()?;
        if raw_slice_type > 9 {
            return Err(invalid(format!(
                "H.264 slice_type {raw_slice_type} out of range 0..=9"
            )));
        }
        let slice_type = (raw_slice_type % 5) as u8;

        let pps_id_u32 = br.read_ue()?;
        if pps_id_u32 > 255 {
            return Err(invalid("slice pps_id out of range 0..=255"));
        }
        let pps_id = pps_id_u32 as u8;
        let pps = pps_table[usize::from(pps_id)]
            .as_ref()
            .ok_or_else(|| invalid(format!("slice references missing PPS {pps_id}")))?;
        let sps = sps_table[usize::from(pps.sps_id)].as_ref().ok_or_else(|| {
            invalid(format!(
                "PPS {pps_id} references missing SPS {}",
                pps.sps_id
            ))
        })?;

        if sps.separate_colour_plane_flag {
            let _colour_plane_id = br.read_bits(2)?;
        }

        let frame_num_bits = u32::from(sps.log2_max_frame_num_minus4) + 4;
        let frame_num = br.read_bits(frame_num_bits)? as u16;

        let mut field_pic_flag = false;
        let mut bottom_field_flag = false;
        if !sps.frame_mbs_only_flag {
            field_pic_flag = br.read_flag()?;
            if field_pic_flag {
                bottom_field_flag = br.read_flag()?;
            }
        }
        if field_pic_flag {
            return Err(unsupported(
                "interlaced field pictures (field_pic_flag=1) are not supported in WP-4",
            ));
        }

        let idr_pic_id = if is_idr { br.read_ue()? } else { 0 };

        let mut pic_order_cnt_lsb = 0_u32;
        let mut delta_pic_order_cnt_bottom = 0_i32;
        let mut delta_pic_order_cnt = [0_i32; 2];

        if sps.pic_order_cnt_type == 0 {
            let poc_bits = u32::from(sps.log2_max_pic_order_cnt_lsb_minus4) + 4;
            pic_order_cnt_lsb = br.read_bits(poc_bits)?;
            if pps.bottom_field_pic_order_in_frame_present_flag && !field_pic_flag {
                delta_pic_order_cnt_bottom = br.read_se()?;
            }
        } else if sps.pic_order_cnt_type == 1 && !sps.delta_pic_order_always_zero_flag {
            delta_pic_order_cnt[0] = br.read_se()?;
            if pps.bottom_field_pic_order_in_frame_present_flag && !field_pic_flag {
                delta_pic_order_cnt[1] = br.read_se()?;
            }
        }

        let redundant_pic_cnt = if pps.redundant_pic_cnt_present_flag {
            br.read_ue()?
        } else {
            0
        };

        let direct_spatial_mv_pred_flag = if slice_type == SLICE_TYPE_B {
            br.read_flag()?
        } else {
            false
        };

        let mut num_ref_idx_l0_active_minus1 = pps.num_ref_idx_l0_default_active_minus1;
        let mut num_ref_idx_l1_active_minus1 = pps.num_ref_idx_l1_default_active_minus1;
        if matches!(slice_type, SLICE_TYPE_P | SLICE_TYPE_SP | SLICE_TYPE_B) {
            let override_flag = br.read_flag()?;
            if override_flag {
                let l0 = br.read_ue()?;
                if l0 > 31 {
                    return Err(invalid("num_ref_idx_l0_active_minus1 exceeds 31"));
                }
                num_ref_idx_l0_active_minus1 = l0 as u8;
                if slice_type == SLICE_TYPE_B {
                    let l1 = br.read_ue()?;
                    if l1 > 31 {
                        return Err(invalid("num_ref_idx_l1_active_minus1 exceeds 31"));
                    }
                    num_ref_idx_l1_active_minus1 = l1 as u8;
                }
            }
        }

        // ref_pic_list_modification() (ITU-T H.264 7.3.3.1)
        let mut ref_pic_list_mod_l0 = Vec::new();
        let mut ref_pic_list_mod_l1 = Vec::new();
        if !matches!(slice_type, SLICE_TYPE_I | SLICE_TYPE_SI) && br.read_flag()? {
            parse_rplm(&mut br, sps, &mut ref_pic_list_mod_l0)?;
        }
        if slice_type == SLICE_TYPE_B && br.read_flag()? {
            parse_rplm(&mut br, sps, &mut ref_pic_list_mod_l1)?;
        }

        // pred_weight_table() (ITU-T H.264 7.3.3.2)
        let mut pred_weight = PredWeightTable::default();
        let has_pred_weight = (pps.weighted_pred_flag
            && matches!(slice_type, SLICE_TYPE_P | SLICE_TYPE_SP))
            || (pps.weighted_bipred_idc == 1 && slice_type == SLICE_TYPE_B);
        if has_pred_weight {
            parse_pred_weight_table(
                &mut br,
                sps,
                slice_type,
                num_ref_idx_l0_active_minus1,
                num_ref_idx_l1_active_minus1,
                &mut pred_weight,
            )?;
        }

        // dec_ref_pic_marking() (ITU-T H.264 7.3.3.3)
        let mut no_output_of_prior_pics_flag = false;
        let mut long_term_reference_flag = false;
        let mut adaptive_ref_pic_marking_mode_flag = false;
        let mut mmco_ops = Vec::new();
        if nal_ref_idc != 0 {
            if is_idr {
                no_output_of_prior_pics_flag = br.read_flag()?;
                long_term_reference_flag = br.read_flag()?;
            } else {
                adaptive_ref_pic_marking_mode_flag = br.read_flag()?;
                if adaptive_ref_pic_marking_mode_flag {
                    // WP-4 rejects field pictures (`field_pic_flag=1`), so MaxPicNum == MaxFrameNum.
                    let max_pic_num = sps.max_frame_num();
                    let max_ref_frames = u32::from(sps.max_num_ref_frames);
                    loop {
                        let op = br.read_ue()?;
                        if op == 0 {
                            break;
                        }
                        if mmco_ops.len() >= MAX_MMCO_OPS {
                            return Err(invalid("MMCO list exceeds safety limit"));
                        }
                        let parsed = match op {
                            1 => {
                                let diff = br.read_ue()?;
                                if diff >= max_pic_num {
                                    return Err(invalid(format!(
                                        "MMCO1 difference_of_pic_nums_minus1 {diff} out of range 0..{max_pic_num}"
                                    )));
                                }
                                MmcoOp::UnmarkShortTerm(diff)
                            }
                            2 => {
                                let lt_num = br.read_ue()?;
                                if lt_num >= max_ref_frames {
                                    return Err(invalid(format!(
                                        "MMCO2 long_term_pic_num {lt_num} out of range 0..{max_ref_frames}"
                                    )));
                                }
                                MmcoOp::UnmarkLongTerm(lt_num)
                            }
                            3 => {
                                let diff_pic_num_minus1 = br.read_ue()?;
                                if diff_pic_num_minus1 >= max_pic_num {
                                    return Err(invalid(format!(
                                        "MMCO3 difference_of_pic_nums_minus1 {diff_pic_num_minus1} out of range 0..{max_pic_num}"
                                    )));
                                }
                                let long_term_frame_idx = br.read_ue()?;
                                if long_term_frame_idx >= max_ref_frames {
                                    return Err(invalid(format!(
                                        "MMCO3 long_term_frame_idx {long_term_frame_idx} out of range 0..{max_ref_frames}"
                                    )));
                                }
                                MmcoOp::ShortToLong {
                                    diff_pic_num_minus1,
                                    long_term_frame_idx,
                                }
                            }
                            4 => {
                                let max_lt_plus1 = br.read_ue()?;
                                if max_lt_plus1 > max_ref_frames {
                                    return Err(invalid(format!(
                                        "MMCO4 max_long_term_frame_idx_plus1 {max_lt_plus1} exceeds max_num_ref_frames ({max_ref_frames})"
                                    )));
                                }
                                MmcoOp::SetMaxLongTermIdx(max_lt_plus1)
                            }
                            5 => MmcoOp::ResetAll,
                            6 => {
                                let long_term_frame_idx = br.read_ue()?;
                                if long_term_frame_idx >= max_ref_frames {
                                    return Err(invalid(format!(
                                        "MMCO6 long_term_frame_idx {long_term_frame_idx} out of range 0..{max_ref_frames}"
                                    )));
                                }
                                MmcoOp::CurrentAsLongTerm(long_term_frame_idx)
                            }
                            _ => {
                                return Err(invalid(format!(
                                    "invalid memory_management_control_operation {op}"
                                )));
                            }
                        };
                        mmco_ops.push(parsed);
                    }
                }
            }
        }

        let cabac_init_idc = if pps.entropy_coding_mode_flag
            && !matches!(slice_type, SLICE_TYPE_I | SLICE_TYPE_SI)
        {
            let idc = br.read_ue()?;
            if idc > 2 {
                return Err(invalid("cabac_init_idc out of range 0..=2"));
            }
            idc as u8
        } else {
            0
        };

        let slice_qp_delta =
            i8::try_from(br.read_se()?).map_err(|_| invalid("slice_qp_delta out of i8 range"))?;

        if matches!(slice_type, SLICE_TYPE_SP | SLICE_TYPE_SI) {
            if slice_type == SLICE_TYPE_SP {
                let _sp_for_switch_flag = br.read_flag()?;
            }
            let _slice_qs_delta = br.read_se()?;
        }

        let mut disable_deblocking_filter_idc = 0_u8;
        let mut slice_alpha_c0_offset_div2 = 0_i8;
        let mut slice_beta_offset_div2 = 0_i8;
        if pps.deblocking_filter_control_present_flag {
            let idc = br.read_ue()?;
            if idc > 2 {
                return Err(invalid("disable_deblocking_filter_idc out of range 0..=2"));
            }
            disable_deblocking_filter_idc = idc as u8;
            if disable_deblocking_filter_idc != 1 {
                let alpha = i8::try_from(br.read_se()?)
                    .map_err(|_| invalid("slice_alpha_c0_offset_div2 out of i8 range"))?;
                let beta = i8::try_from(br.read_se()?)
                    .map_err(|_| invalid("slice_beta_offset_div2 out of i8 range"))?;
                if !(-6..=6).contains(&alpha) || !(-6..=6).contains(&beta) {
                    return Err(invalid("deblocking filter offsets out of range -6..=6"));
                }
                slice_alpha_c0_offset_div2 = alpha;
                slice_beta_offset_div2 = beta;
            }
        }

        // Total bit offset from the start of the NAL unit (1-byte NAL header = 8 bits + RBSP bits).
        let bit_offset_usize = br
            .bits_consumed()
            .checked_add(8)
            .ok_or_else(|| invalid("slice_data_bit_offset overflow"))?;
        let slice_data_bit_offset = u16::try_from(bit_offset_usize)
            .map_err(|_| invalid("slice_data_bit_offset overflows u16"))?;

        Ok(Self {
            nal_ref_idc,
            nal_unit_type,
            is_idr,
            first_mb_in_slice,
            slice_type,
            pps_id,
            sps_id: pps.sps_id,
            frame_num,
            field_pic_flag,
            bottom_field_flag,
            idr_pic_id,
            pic_order_cnt_lsb,
            delta_pic_order_cnt_bottom,
            delta_pic_order_cnt,
            redundant_pic_cnt,
            direct_spatial_mv_pred_flag,
            num_ref_idx_l0_active_minus1,
            num_ref_idx_l1_active_minus1,
            ref_pic_list_mod_l0,
            ref_pic_list_mod_l1,
            pred_weight,
            no_output_of_prior_pics_flag,
            long_term_reference_flag,
            adaptive_ref_pic_marking_mode_flag,
            mmco_ops,
            cabac_init_idc,
            slice_qp_delta,
            disable_deblocking_filter_idc,
            slice_alpha_c0_offset_div2,
            slice_beta_offset_div2,
            slice_data_bit_offset,
        })
    }

    /// Returns `true` when `next` starts a new primary coded picture (ITU-T H.264 7.4.1.2.4).
    pub(crate) fn starts_new_picture(&self, next: &Self, sps: &Sps) -> bool {
        if self.frame_num != next.frame_num
            || self.pps_id != next.pps_id
            || self.field_pic_flag != next.field_pic_flag
            || (self.field_pic_flag && self.bottom_field_flag != next.bottom_field_flag)
            || ((self.nal_ref_idc == 0) != (next.nal_ref_idc == 0))
            || self.is_idr != next.is_idr
            || (self.is_idr && self.idr_pic_id != next.idr_pic_id)
        {
            return true;
        }
        if sps.pic_order_cnt_type == 0
            && (self.pic_order_cnt_lsb != next.pic_order_cnt_lsb
                || self.delta_pic_order_cnt_bottom != next.delta_pic_order_cnt_bottom)
        {
            return true;
        }
        if sps.pic_order_cnt_type == 1 && self.delta_pic_order_cnt != next.delta_pic_order_cnt {
            return true;
        }
        false
    }
}

fn parse_rplm(
    br: &mut RbspReader<'_>,
    sps: &Sps,
    out: &mut Vec<RefPicListMod>,
) -> Result<(), CodecError> {
    // WP-4 rejects field pictures (`field_pic_flag=1`), so MaxPicNum == MaxFrameNum.
    let max_pic_num = sps.max_frame_num();
    let max_ref_frames = u32::from(sps.max_num_ref_frames);
    loop {
        let idc = br.read_ue()?;
        if idc == 3 {
            break;
        }
        if out.len() >= MAX_RPLM_OPS {
            return Err(invalid("ref_pic_list_modification exceeds 32 entries"));
        }
        match idc {
            0 => {
                let diff = br.read_ue()?;
                if diff >= max_pic_num {
                    return Err(invalid(format!(
                        "abs_diff_pic_num_minus1 {diff} out of range 0..{max_pic_num}"
                    )));
                }
                out.push(RefPicListMod::ShortTermSub(diff));
            }
            1 => {
                let diff = br.read_ue()?;
                if diff >= max_pic_num {
                    return Err(invalid(format!(
                        "abs_diff_pic_num_minus1 {diff} out of range 0..{max_pic_num}"
                    )));
                }
                out.push(RefPicListMod::ShortTermAdd(diff));
            }
            2 => {
                let lt_num = br.read_ue()?;
                if lt_num >= max_ref_frames {
                    return Err(invalid(format!(
                        "long_term_pic_num {lt_num} out of range 0..{max_ref_frames}"
                    )));
                }
                out.push(RefPicListMod::LongTerm(lt_num));
            }
            _ => {
                return Err(invalid(format!(
                    "invalid modification_of_pic_nums_idc {idc}"
                )));
            }
        }
    }
    Ok(())
}

fn parse_pred_weight_table(
    br: &mut RbspReader<'_>,
    sps: &Sps,
    slice_type: u8,
    num_l0_minus1: u8,
    num_l1_minus1: u8,
    out: &mut PredWeightTable,
) -> Result<(), CodecError> {
    let luma_denom = br.read_ue()?;
    if luma_denom > 7 {
        return Err(invalid("luma_log2_weight_denom out of range 0..=7"));
    }
    out.luma_log2_weight_denom = luma_denom as u8;
    let chroma_array_type = if sps.separate_colour_plane_flag {
        0
    } else {
        sps.chroma_format_idc
    };
    if chroma_array_type != 0 {
        let chroma_denom = br.read_ue()?;
        if chroma_denom > 7 {
            return Err(invalid("chroma_log2_weight_denom out of range 0..=7"));
        }
        out.chroma_log2_weight_denom = chroma_denom as u8;
    }

    let default_luma = 1_i16 << out.luma_log2_weight_denom;
    let default_chroma = 1_i16 << out.chroma_log2_weight_denom;

    let n_l0 = (usize::from(num_l0_minus1) + 1).min(MAX_REF_LIST_LEN);
    for i in 0..n_l0 {
        out.luma_weight_l0[i] = default_luma;
        out.luma_offset_l0[i] = 0;
        if br.read_flag()? {
            out.luma_weight_l0_flag = 1;
            out.luma_weight_l0[i] = read_weight_i16(br)?;
            out.luma_offset_l0[i] = read_weight_i16(br)?;
        }
        if chroma_array_type != 0 {
            out.chroma_weight_l0[i] = [default_chroma, default_chroma];
            out.chroma_offset_l0[i] = [0, 0];
            if br.read_flag()? {
                out.chroma_weight_l0_flag = 1;
                for j in 0..2 {
                    out.chroma_weight_l0[i][j] = read_weight_i16(br)?;
                    out.chroma_offset_l0[i][j] = read_weight_i16(br)?;
                }
            }
        }
    }

    if slice_type == SLICE_TYPE_B {
        let n_l1 = (usize::from(num_l1_minus1) + 1).min(MAX_REF_LIST_LEN);
        for i in 0..n_l1 {
            out.luma_weight_l1[i] = default_luma;
            out.luma_offset_l1[i] = 0;
            if br.read_flag()? {
                out.luma_weight_l1_flag = 1;
                out.luma_weight_l1[i] = read_weight_i16(br)?;
                out.luma_offset_l1[i] = read_weight_i16(br)?;
            }
            if chroma_array_type != 0 {
                out.chroma_weight_l1[i] = [default_chroma, default_chroma];
                out.chroma_offset_l1[i] = [0, 0];
                if br.read_flag()? {
                    out.chroma_weight_l1_flag = 1;
                    for j in 0..2 {
                        out.chroma_weight_l1[i][j] = read_weight_i16(br)?;
                        out.chroma_offset_l1[i][j] = read_weight_i16(br)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn read_weight_i16(br: &mut RbspReader<'_>) -> Result<i16, CodecError> {
    let v = br.read_se()?;
    if !(-128..=127).contains(&v) {
        return Err(invalid(
            "pred_weight_table coefficient out of range [-128, 127]",
        ));
    }
    Ok(v as i16)
}

// ---------------------------------------------------------------------------------------------
// POC calculation & Decoded Picture Buffer (DPB)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DpbPic {
    /// Index into the backend's VA surface pool (0..pool_len).
    pub surface_slot: usize,
    /// `frame_num` for short-term refs, or `long_term_frame_idx` for long-term refs.
    pub frame_num: u16,
    /// `FrameNumWrap` / `PicNum` updated per current slice (ITU-T H.264 8.2.4.1).
    pub pic_num: i32,
    pub long_term_frame_idx: Option<u32>,
    pub top_poc: i32,
    pub bottom_poc: i32,
    pub pts: i64,
    pub is_reference: bool,
    pub is_long_term: bool,
    pub needs_output: bool,
}

impl DpbPic {
    pub(crate) fn poc(&self) -> i32 {
        self.top_poc.min(self.bottom_poc)
    }

    /// `frame_idx` reported in `VAPictureH264`: `long_term_frame_idx` for long-term refs,
    /// otherwise `frame_num`.
    pub(crate) fn va_frame_idx(&self) -> u32 {
        if self.is_long_term {
            self.long_term_frame_idx
                .unwrap_or(u32::from(self.frame_num))
        } else {
            u32::from(self.frame_num)
        }
    }
}

/// Manages H.264 Picture Order Count state, reference picture lists, and DPB slots.
#[derive(Debug, Default)]
pub(crate) struct H264Dpb {
    entries: Vec<DpbPic>,
    prev_poc_msb: i32,
    prev_poc_lsb: i32,
    prev_frame_num: u16,
    prev_frame_num_offset: i32,
    max_long_term_frame_idx: Option<u32>,
}

impl H264Dpb {
    pub(crate) fn reset(&mut self) {
        self.entries.clear();
        self.prev_poc_msb = 0;
        self.prev_poc_lsb = 0;
        self.prev_frame_num = 0;
        self.prev_frame_num_offset = 0;
        self.max_long_term_frame_idx = None;
    }

    pub(crate) fn reference_entries(&self) -> impl Iterator<Item = &DpbPic> {
        self.entries.iter().filter(|e| e.is_reference)
    }

    /// Returns whether `surface_slot` is currently referenced or still awaiting output.
    pub(crate) fn is_slot_in_use(&self, surface_slot: usize) -> bool {
        self.entries
            .iter()
            .any(|e| e.surface_slot == surface_slot && (e.is_reference || e.needs_output))
    }

    /// Computes `(top_poc, bottom_poc)` for the incoming picture (ITU-T H.264 8.2.1).
    pub(crate) fn compute_poc(&mut self, sps: &Sps, sh: &SliceHeader) -> (i32, i32) {
        if sh.is_idr {
            self.prev_poc_msb = 0;
            self.prev_poc_lsb = 0;
            self.prev_frame_num = 0;
            self.prev_frame_num_offset = 0;
        }
        match sps.pic_order_cnt_type {
            0 => {
                let max_lsb = sps.max_pic_order_cnt_lsb();
                let lsb = sh.pic_order_cnt_lsb as i32;
                let msb = if sh.is_idr {
                    0
                } else if lsb < self.prev_poc_lsb && (self.prev_poc_lsb - lsb) >= (max_lsb / 2) {
                    self.prev_poc_msb.wrapping_add(max_lsb)
                } else if lsb > self.prev_poc_lsb && (lsb - self.prev_poc_lsb) > (max_lsb / 2) {
                    self.prev_poc_msb.wrapping_sub(max_lsb)
                } else {
                    self.prev_poc_msb
                };
                let top = msb.wrapping_add(lsb);
                let bottom = top.wrapping_add(sh.delta_pic_order_cnt_bottom);
                if sh.nal_ref_idc != 0 {
                    self.prev_poc_msb = msb;
                    self.prev_poc_lsb = lsb;
                }
                (top, bottom)
            }
            1 => {
                let max_fn = sps.max_frame_num() as i32;
                let fn_i32 = i32::from(sh.frame_num);
                let frame_num_offset = if sh.is_idr {
                    0
                } else if self.prev_frame_num > sh.frame_num {
                    self.prev_frame_num_offset.wrapping_add(max_fn)
                } else {
                    self.prev_frame_num_offset
                };
                let cycle_len = sps.offset_for_ref_frame.len() as i32;
                let mut abs_frame_num = if cycle_len != 0 {
                    frame_num_offset.wrapping_add(fn_i32)
                } else {
                    0
                };
                if sh.nal_ref_idc == 0 && abs_frame_num > 0 {
                    abs_frame_num -= 1;
                }
                let expected = if abs_frame_num > 0 && cycle_len > 0 {
                    let cycle = (abs_frame_num - 1) / cycle_len;
                    let idx = ((abs_frame_num - 1) % cycle_len) as usize;
                    let sum_cycle: i32 = sps
                        .offset_for_ref_frame
                        .iter()
                        .fold(0_i32, |a, &b| a.wrapping_add(b));
                    let sum_partial: i32 = sps.offset_for_ref_frame[..=idx]
                        .iter()
                        .fold(0_i32, |a, &b| a.wrapping_add(b));
                    cycle.wrapping_mul(sum_cycle).wrapping_add(sum_partial)
                } else {
                    0
                };
                let expected = if sh.nal_ref_idc == 0 {
                    expected.wrapping_add(sps.offset_for_non_ref_pic)
                } else {
                    expected
                };
                let top = expected.wrapping_add(sh.delta_pic_order_cnt[0]);
                let bottom = top
                    .wrapping_add(sps.offset_for_top_to_bottom_field)
                    .wrapping_add(sh.delta_pic_order_cnt[1]);
                self.prev_frame_num = sh.frame_num;
                self.prev_frame_num_offset = frame_num_offset;
                (top, bottom)
            }
            _ => {
                // POC type 2
                let max_fn = sps.max_frame_num() as i32;
                let fn_i32 = i32::from(sh.frame_num);
                let frame_num_offset = if sh.is_idr {
                    0
                } else if self.prev_frame_num > sh.frame_num {
                    self.prev_frame_num_offset.wrapping_add(max_fn)
                } else {
                    self.prev_frame_num_offset
                };
                let temp = if sh.is_idr {
                    0
                } else if sh.nal_ref_idc == 0 {
                    2_i32
                        .wrapping_mul(frame_num_offset.wrapping_add(fn_i32))
                        .wrapping_sub(1)
                } else {
                    2_i32.wrapping_mul(frame_num_offset.wrapping_add(fn_i32))
                };
                self.prev_frame_num = sh.frame_num;
                self.prev_frame_num_offset = frame_num_offset;
                (temp, temp)
            }
        }
    }

    /// Updates `pic_num` for all short-term reference entries relative to `sh.frame_num`.
    pub(crate) fn update_pic_nums(&mut self, sps: &Sps, sh: &SliceHeader) {
        let max_fn = sps.max_frame_num() as i32;
        let curr_fn = i32::from(sh.frame_num);
        for e in &mut self.entries {
            if e.is_reference && !e.is_long_term {
                let fn_val = i32::from(e.frame_num);
                e.pic_num = if fn_val > curr_fn {
                    fn_val - max_fn
                } else {
                    fn_val
                };
            }
        }
    }

    /// Builds `RefPicList0` and `RefPicList1` for `sh` (ITU-T H.264 8.2.4.2 & 8.2.4.3).
    pub(crate) fn build_ref_lists(
        &self,
        sps: &Sps,
        sh: &SliceHeader,
        curr_poc: i32,
    ) -> (Vec<DpbPic>, Vec<DpbPic>) {
        if matches!(sh.slice_type, SLICE_TYPE_I | SLICE_TYPE_SI) {
            return (Vec::new(), Vec::new());
        }

        let short_refs: Vec<DpbPic> = self
            .entries
            .iter()
            .copied()
            .filter(|e| e.is_reference && !e.is_long_term)
            .collect();
        let mut long_refs: Vec<DpbPic> = self
            .entries
            .iter()
            .copied()
            .filter(|e| e.is_reference && e.is_long_term)
            .collect();
        long_refs.sort_by_key(|e| e.long_term_frame_idx.unwrap_or(0));

        let mut list0 = Vec::new();
        let mut list1 = Vec::new();

        if sh.slice_type == SLICE_TYPE_B {
            // L0: short-term POC <= curr_poc descending, then POC > curr_poc ascending, then long-term.
            let mut before: Vec<DpbPic> = short_refs
                .iter()
                .copied()
                .filter(|e| e.poc() <= curr_poc)
                .collect();
            before.sort_by_key(|a| std::cmp::Reverse(a.poc()));
            let mut after: Vec<DpbPic> = short_refs
                .iter()
                .copied()
                .filter(|e| e.poc() > curr_poc)
                .collect();
            after.sort_by_key(DpbPic::poc);

            list0.extend_from_slice(&before);
            list0.extend_from_slice(&after);
            list0.extend_from_slice(&long_refs);

            // L1: short-term POC > curr_poc ascending, then POC <= curr_poc descending, then long-term.
            list1.extend_from_slice(&after);
            list1.extend_from_slice(&before);
            list1.extend_from_slice(&long_refs);

            if list1.len() > 1 && list0 == list1 {
                list1.swap(0, 1);
            }
        } else {
            // P / SP slice: short-term descending by pic_num, then long-term ascending.
            let mut st = short_refs;
            st.sort_by_key(|a| std::cmp::Reverse(a.pic_num));
            list0.extend_from_slice(&st);
            list0.extend_from_slice(&long_refs);
        }

        let n_l0 = (usize::from(sh.num_ref_idx_l0_active_minus1) + 1).min(MAX_REF_LIST_LEN);
        apply_rplm(
            &mut list0,
            &self.entries,
            &sh.ref_pic_list_mod_l0,
            sps,
            sh.frame_num,
            n_l0,
        );
        list0.truncate(n_l0);

        if sh.slice_type == SLICE_TYPE_B {
            let n_l1 = (usize::from(sh.num_ref_idx_l1_active_minus1) + 1).min(MAX_REF_LIST_LEN);
            apply_rplm(
                &mut list1,
                &self.entries,
                &sh.ref_pic_list_mod_l1,
                sps,
                sh.frame_num,
                n_l1,
            );
            list1.truncate(n_l1);
        }

        (list0, list1)
    }

    /// Inserts the newly decoded picture and executes `dec_ref_pic_marking()`, returning any
    /// pictures ready for display output (in ascending POC order).
    pub(crate) fn commit_picture(
        &mut self,
        sps: &Sps,
        sh: &SliceHeader,
        pic: DpbPic,
    ) -> Vec<DpbPic> {
        let mut ready = Vec::new();
        let mut current = pic;

        if sh.is_idr {
            // Drain prior pictures before resetting on IDR.
            if !sh.no_output_of_prior_pics_flag {
                ready.extend(self.drain_all_output());
            } else {
                self.entries.clear();
            }
            // Mark all remaining references unused.
            for e in &mut self.entries {
                e.is_reference = false;
                e.is_long_term = false;
            }
            self.max_long_term_frame_idx = if sh.long_term_reference_flag {
                Some(0)
            } else {
                None
            };
            current.is_reference = sh.nal_ref_idc != 0;
            current.is_long_term = sh.long_term_reference_flag;
            current.long_term_frame_idx = if sh.long_term_reference_flag {
                Some(0)
            } else {
                None
            };
        } else if sh.nal_ref_idc != 0 {
            current.is_reference = true;
            current.is_long_term = false;
            if sh.adaptive_ref_pic_marking_mode_flag {
                self.apply_mmco(sps, sh, &mut current, &mut ready);
            } else {
                // Sliding window reference picture marking (H.264 8.2.5.3).
                let max_refs = usize::from(sps.max_num_ref_frames).max(1);
                let ref_count = self.entries.iter().filter(|e| e.is_reference).count();
                if ref_count >= max_refs {
                    // Evict short-term reference with smallest FrameNumWrap (`pic_num`).
                    if let Some((idx, _)) = self
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e.is_reference && !e.is_long_term)
                        .min_by_key(|(_, e)| e.pic_num)
                    {
                        self.entries[idx].is_reference = false;
                    }
                }
            }
        } else {
            current.is_reference = false;
            current.is_long_term = false;
        }

        // Remove entries that are neither referenced nor awaiting output.
        self.entries.retain(|e| e.is_reference || e.needs_output);

        // Enforce hard ceiling so malformed streams cannot grow DPB unboundedly.
        while self.entries.len() >= MAX_DPB_FRAMES {
            if let Some(out_pic) = self.pop_lowest_poc_output() {
                ready.push(out_pic);
            } else {
                self.entries.remove(0);
            }
            self.entries.retain(|e| e.is_reference || e.needs_output);
        }

        self.entries.push(current);

        // Bump output frames whenever queued output exceeds `reorder_depth`.
        let reorder_depth = sps.reorder_depth();
        while self.entries.iter().filter(|e| e.needs_output).count() > reorder_depth {
            if let Some(out_pic) = self.pop_lowest_poc_output() {
                ready.push(out_pic);
            } else {
                break;
            }
        }
        self.entries.retain(|e| e.is_reference || e.needs_output);
        ready
    }

    /// Drains all pictures awaiting output in ascending POC order (called on `flush()` or IDR).
    pub(crate) fn drain_all_output(&mut self) -> Vec<DpbPic> {
        let mut out = Vec::new();
        while let Some(p) = self.pop_lowest_poc_output() {
            out.push(p);
        }
        self.entries.retain(|e| e.is_reference || e.needs_output);
        out
    }

    fn pop_lowest_poc_output(&mut self) -> Option<DpbPic> {
        let (idx, _) = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.needs_output)
            .min_by_key(|(_, e)| (e.poc(), e.pts))?;
        self.entries[idx].needs_output = false;
        Some(self.entries[idx])
    }

    fn apply_mmco(
        &mut self,
        sps: &Sps,
        sh: &SliceHeader,
        current: &mut DpbPic,
        ready: &mut Vec<DpbPic>,
    ) {
        let curr_pic_num = i32::from(sh.frame_num);
        let _ = sps;
        for &op in &sh.mmco_ops {
            match op {
                MmcoOp::UnmarkShortTerm(diff) => {
                    let Some(delta) = i32::try_from(diff).ok().and_then(|d| d.checked_add(1))
                    else {
                        continue;
                    };
                    let Some(target) = curr_pic_num.checked_sub(delta) else {
                        continue;
                    };
                    for e in &mut self.entries {
                        if e.is_reference && !e.is_long_term && e.pic_num == target {
                            e.is_reference = false;
                        }
                    }
                }
                MmcoOp::UnmarkLongTerm(lt_num) => {
                    for e in &mut self.entries {
                        if e.is_reference && e.is_long_term && e.long_term_frame_idx == Some(lt_num)
                        {
                            e.is_reference = false;
                            e.is_long_term = false;
                        }
                    }
                }
                MmcoOp::ShortToLong {
                    diff_pic_num_minus1,
                    long_term_frame_idx,
                } => {
                    let Some(delta) = i32::try_from(diff_pic_num_minus1)
                        .ok()
                        .and_then(|d| d.checked_add(1))
                    else {
                        continue;
                    };
                    let Some(target) = curr_pic_num.checked_sub(delta) else {
                        continue;
                    };
                    for e in &mut self.entries {
                        if e.is_reference
                            && e.is_long_term
                            && e.long_term_frame_idx == Some(long_term_frame_idx)
                        {
                            e.is_reference = false;
                            e.is_long_term = false;
                        }
                    }
                    for e in &mut self.entries {
                        if e.is_reference && !e.is_long_term && e.pic_num == target {
                            e.is_long_term = true;
                            e.long_term_frame_idx = Some(long_term_frame_idx);
                        }
                    }
                }
                MmcoOp::SetMaxLongTermIdx(max_plus1) => {
                    if max_plus1 == 0 {
                        self.max_long_term_frame_idx = None;
                        for e in &mut self.entries {
                            if e.is_long_term {
                                e.is_reference = false;
                                e.is_long_term = false;
                            }
                        }
                    } else {
                        let max_idx = max_plus1 - 1;
                        self.max_long_term_frame_idx = Some(max_idx);
                        for e in &mut self.entries {
                            if e.is_long_term
                                && e.long_term_frame_idx.is_some_and(|idx| idx > max_idx)
                            {
                                e.is_reference = false;
                                e.is_long_term = false;
                            }
                        }
                    }
                }
                MmcoOp::ResetAll => {
                    ready.extend(self.drain_all_output());
                    for e in &mut self.entries {
                        e.is_reference = false;
                        e.is_long_term = false;
                    }
                    self.max_long_term_frame_idx = None;
                    let min_poc = current.top_poc.min(current.bottom_poc);
                    current.top_poc = current.top_poc.wrapping_sub(min_poc);
                    current.bottom_poc = current.bottom_poc.wrapping_sub(min_poc);
                    // Per ITU-T H.264 8.2.1.1, after MMCO5 on a frame, `prevPicOrderCntMsb = 0`
                    // and `prevPicOrderCntLsb` equals the adjusted top POC (`top - min(top, bottom)`).
                    self.prev_poc_msb = 0;
                    self.prev_poc_lsb = current.top_poc;
                    self.prev_frame_num = 0;
                    self.prev_frame_num_offset = 0;
                }
                MmcoOp::CurrentAsLongTerm(lt_idx) => {
                    for e in &mut self.entries {
                        if e.is_reference && e.is_long_term && e.long_term_frame_idx == Some(lt_idx)
                        {
                            e.is_reference = false;
                            e.is_long_term = false;
                        }
                    }
                    current.is_long_term = true;
                    current.long_term_frame_idx = Some(lt_idx);
                }
            }
        }
    }
}

fn apply_rplm(
    list: &mut Vec<DpbPic>,
    dpb: &[DpbPic],
    mods: &[RefPicListMod],
    sps: &Sps,
    curr_frame_num: u16,
    active_len: usize,
) {
    if mods.is_empty() || active_len == 0 {
        return;
    }
    let max_pic_num = sps.max_frame_num() as i32;
    let curr_pic_num = i32::from(curr_frame_num);
    let mut pic_num_pred = curr_pic_num;
    let mut ref_idx = 0_usize;

    for &m in mods {
        if ref_idx >= active_len {
            break;
        }
        let target = match m {
            RefPicListMod::ShortTermSub(diff) => {
                let Some(delta) = i32::try_from(diff).ok().and_then(|d| d.checked_add(1)) else {
                    continue;
                };
                let Some(mut no_wrap) = pic_num_pred.checked_sub(delta) else {
                    continue;
                };
                if no_wrap < 0 {
                    let Some(wrapped) = no_wrap.checked_add(max_pic_num) else {
                        continue;
                    };
                    no_wrap = wrapped;
                }
                pic_num_pred = no_wrap;
                let pic_num = if no_wrap > curr_pic_num {
                    let Some(sub) = no_wrap.checked_sub(max_pic_num) else {
                        continue;
                    };
                    sub
                } else {
                    no_wrap
                };
                dpb.iter()
                    .copied()
                    .find(|e| e.is_reference && !e.is_long_term && e.pic_num == pic_num)
            }
            RefPicListMod::ShortTermAdd(diff) => {
                let Some(delta) = i32::try_from(diff).ok().and_then(|d| d.checked_add(1)) else {
                    continue;
                };
                let Some(mut no_wrap) = pic_num_pred.checked_add(delta) else {
                    continue;
                };
                if no_wrap >= max_pic_num {
                    let Some(wrapped) = no_wrap.checked_sub(max_pic_num) else {
                        continue;
                    };
                    no_wrap = wrapped;
                }
                pic_num_pred = no_wrap;
                let pic_num = if no_wrap > curr_pic_num {
                    let Some(sub) = no_wrap.checked_sub(max_pic_num) else {
                        continue;
                    };
                    sub
                } else {
                    no_wrap
                };
                dpb.iter()
                    .copied()
                    .find(|e| e.is_reference && !e.is_long_term && e.pic_num == pic_num)
            }
            RefPicListMod::LongTerm(lt_num) => dpb.iter().copied().find(|e| {
                e.is_reference && e.is_long_term && e.long_term_frame_idx == Some(lt_num)
            }),
        };

        if let Some(found) = target {
            if let Some(existing) = list[ref_idx..]
                .iter()
                .position(|e| e.surface_slot == found.surface_slot)
            {
                list.remove(ref_idx + existing);
            }
            list.insert(ref_idx, found);
            ref_idx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wp_f1_h264_fixture_sps_pps_slices_and_dpb() {
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("codec")
            .join("pattern_256x256_4f.h264");
        let bytes = std::fs::read(&fixture_path).expect("read WP-F1 H.264 fixture");
        let nals = split_annexb_nals(&bytes).expect("split Annex B NALs");
        assert!(
            nals.len() >= 6,
            "expected SPS + PPS + 4 slices, got {}",
            nals.len()
        );

        let mut sps_table: [Option<Sps>; 32] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<Pps>; 256] = std::array::from_fn(|_| None);
        let mut dpb = H264Dpb::default();
        let mut slice_count = 0_usize;
        let mut pocs = Vec::new();
        let mut prev_sh: Option<SliceHeader> = None;

        for (i, nal) in nals.iter().enumerate() {
            let nal_type = nal[0] & 0x1F;
            match nal_type {
                7 => {
                    let sps = Sps::parse(nal).expect("parse SPS");
                    assert_eq!((sps.display_width, sps.display_height), (256, 256));
                    assert_eq!((sps.coded_width, sps.coded_height), (256, 256));
                    assert_eq!(sps.picture_height_in_mbs_minus1().unwrap(), 15);
                    assert_eq!(sps.chroma_format_idc, 1);
                    assert_eq!(sps.bit_depth_luma_minus8, 0);
                    let id = usize::from(sps.sps_id);
                    sps_table[id] = Some(sps);
                }
                8 => {
                    let pps = Pps::parse(nal, &sps_table).expect("parse PPS");
                    if let Some(sps) = sps_table[usize::from(pps.sps_id)].as_ref() {
                        let matrices = pps.effective_scaling_matrices(sps);
                        assert_eq!(matrices.list_4x4[0][0], 16);
                    }
                    let id = usize::from(pps.pps_id);
                    pps_table[id] = Some(pps);
                }
                1..=5 => {
                    let sh = SliceHeader::parse(nal, &sps_table, &pps_table)
                        .unwrap_or_else(|e| panic!("parse slice #{slice_count}: {e}"));
                    let sps = sps_table[usize::from(sh.sps_id)].as_ref().unwrap();
                    if let Some(prev) = &prev_sh {
                        assert!(
                            prev.starts_new_picture(&sh, sps),
                            "consecutive WP-F1 frames must start new pictures"
                        );
                    }
                    assert!(
                        !sh.starts_new_picture(&sh, sps),
                        "identical slice header must not start a new picture"
                    );
                    let (top_poc, bottom_poc) = dpb.compute_poc(sps, &sh);
                    dpb.update_pic_nums(sps, &sh);
                    let (l0, _l1) = dpb.build_ref_lists(sps, &sh, top_poc.min(bottom_poc));
                    if slice_count == 0 {
                        assert!(sh.is_idr);
                        assert_eq!(sh.slice_type, SLICE_TYPE_I);
                    } else {
                        assert_eq!(sh.slice_type, SLICE_TYPE_P);
                        assert!(
                            !l0.is_empty(),
                            "P-slice #{slice_count} must have L0 reference"
                        );
                    }
                    assert!(
                        usize::from(sh.slice_data_bit_offset) < nal.len() * 8,
                        "slice_data_bit_offset out of bounds"
                    );
                    pocs.push(top_poc);
                    let pic = DpbPic {
                        surface_slot: i,
                        frame_num: sh.frame_num,
                        pic_num: i32::from(sh.frame_num),
                        long_term_frame_idx: None,
                        top_poc,
                        bottom_poc,
                        pts: slice_count as i64 * 3000,
                        is_reference: sh.nal_ref_idc != 0,
                        is_long_term: false,
                        needs_output: true,
                    };
                    assert_eq!(pic.va_frame_idx(), u32::from(sh.frame_num));
                    let _ = dpb.commit_picture(sps, &sh, pic);
                    prev_sh = Some(sh);
                    slice_count += 1;
                }
                _ => {}
            }
        }
        assert_eq!(slice_count, 4);
        // Verify POCs strictly increase across the 4 frames.
        for w in pocs.windows(2) {
            assert!(w[1] > w[0], "non-monotonic POCs: {pocs:?}");
        }
    }

    #[test]
    fn dpb_reorders_b_frames_builds_ref_lists_and_applies_sliding_window() {
        let sps = Sps {
            profile_idc: 77,
            constraint_set_flags: 0,
            level_idc: 31,
            sps_id: 0,
            chroma_format_idc: 1,
            separate_colour_plane_flag: false,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            seq_scaling_matrix_present_flag: false,
            scaling_matrices: ScalingMatrices::flat(),
            log2_max_frame_num_minus4: 0,
            pic_order_cnt_type: 0,
            log2_max_pic_order_cnt_lsb_minus4: 0,
            delta_pic_order_always_zero_flag: false,
            offset_for_non_ref_pic: 0,
            offset_for_top_to_bottom_field: 0,
            offset_for_ref_frame: Vec::new(),
            max_num_ref_frames: 2,
            gaps_in_frame_num_value_allowed_flag: false,
            pic_width_in_mbs_minus1: 15,
            pic_height_in_map_units_minus1: 15,
            frame_mbs_only_flag: true,
            mb_adaptive_frame_field_flag: false,
            direct_8x8_inference_flag: true,
            coded_width: 256,
            coded_height: 256,
            display_width: 256,
            display_height: 256,
            crop_left: 0,
            crop_top: 0,
            max_num_reorder_frames: Some(1),
        };

        let make_sh =
            |is_idr: bool, nal_ref_idc: u8, slice_type: u8, frame_num: u16, poc_lsb: u32| {
                SliceHeader {
                    nal_ref_idc,
                    nal_unit_type: if is_idr { 5 } else { 1 },
                    is_idr,
                    first_mb_in_slice: 0,
                    slice_type,
                    pps_id: 0,
                    sps_id: 0,
                    frame_num,
                    field_pic_flag: false,
                    bottom_field_flag: false,
                    idr_pic_id: 0,
                    pic_order_cnt_lsb: poc_lsb,
                    delta_pic_order_cnt_bottom: 0,
                    delta_pic_order_cnt: [0, 0],
                    redundant_pic_cnt: 0,
                    direct_spatial_mv_pred_flag: true,
                    num_ref_idx_l0_active_minus1: 1,
                    num_ref_idx_l1_active_minus1: 1,
                    ref_pic_list_mod_l0: Vec::new(),
                    ref_pic_list_mod_l1: Vec::new(),
                    pred_weight: PredWeightTable::default(),
                    no_output_of_prior_pics_flag: false,
                    long_term_reference_flag: false,
                    adaptive_ref_pic_marking_mode_flag: false,
                    mmco_ops: Vec::new(),
                    cabac_init_idc: 0,
                    slice_qp_delta: 0,
                    disable_deblocking_filter_idc: 0,
                    slice_alpha_c0_offset_div2: 0,
                    slice_beta_offset_div2: 0,
                    slice_data_bit_offset: 32,
                }
            };

        let mut dpb = H264Dpb::default();
        let mut emitted = Vec::new();

        // Decode order: I(poc=0), P(poc=4), B(poc=2, non-ref), P(poc=6)
        let sequence = [
            (0_usize, make_sh(true, 3, SLICE_TYPE_I, 0, 0), 0_i64),
            (1, make_sh(false, 2, SLICE_TYPE_P, 1, 4), 4000),
            (2, make_sh(false, 0, SLICE_TYPE_B, 2, 2), 2000),
            (3, make_sh(false, 2, SLICE_TYPE_P, 2, 6), 6000),
        ];

        for (slot, sh, pts) in sequence {
            let (top_poc, bottom_poc) = dpb.compute_poc(&sps, &sh);
            dpb.update_pic_nums(&sps, &sh);
            if sh.slice_type == SLICE_TYPE_B {
                let (l0, l1) = dpb.build_ref_lists(&sps, &sh, top_poc);
                assert_eq!(l0[0].top_poc, 0, "B-slice L0[0] should be past ref POC 0");
                assert_eq!(l1[0].top_poc, 4, "B-slice L1[0] should be future ref POC 4");
            }
            let pic = DpbPic {
                surface_slot: slot,
                frame_num: sh.frame_num,
                pic_num: i32::from(sh.frame_num),
                long_term_frame_idx: None,
                top_poc,
                bottom_poc,
                pts,
                is_reference: sh.nal_ref_idc != 0,
                is_long_term: false,
                needs_output: true,
            };
            emitted.extend(dpb.commit_picture(&sps, &sh, pic));
        }
        emitted.extend(dpb.drain_all_output());

        let out_pocs: Vec<i32> = emitted.iter().map(DpbPic::poc).collect();
        let out_pts: Vec<i64> = emitted.iter().map(|p| p.pts).collect();
        assert_eq!(
            out_pocs,
            [0, 2, 4, 6],
            "DPB must emit B-frame stream in POC order"
        );
        assert_eq!(
            out_pts,
            [0, 2000, 4000, 6000],
            "PTS must match display order"
        );
        // Sliding window with max_num_ref_frames=2 evicted slot 0 (poc=0), keeping slots 1 and 3.
        let refs: Vec<usize> = dpb.reference_entries().map(|e| e.surface_slot).collect();
        assert_eq!(refs.len(), 2);
        assert!(refs.contains(&1) && refs.contains(&3));
        assert!(dpb.is_slot_in_use(1) && dpb.is_slot_in_use(3));
        assert!(!dpb.is_slot_in_use(0) && !dpb.is_slot_in_use(2));
        dpb.reset();
        assert!(!dpb.is_slot_in_use(1) && !dpb.is_slot_in_use(3));
        assert_eq!(dpb.reference_entries().count(), 0);
    }

    #[test]
    fn avcc_extradata_and_length_prefixed_packets_parse_and_reject_malformed() {
        let avcc = [
            1, 0x4D, 0x40, 0x0D, 0xFF, 0xE1, 0, 3, 0x67, 0x4D, 0x40, 1, 0, 2, 0x68, 0xEB,
        ];
        let parsed = H264Extradata::parse(&avcc).expect("valid avcC");
        assert_eq!(parsed.nal_length_size, Some(4));
        assert_eq!(parsed.param_nals.len(), 2);
        assert_eq!(parsed.param_nals[0], [0x67, 0x4D, 0x40]);
        assert_eq!(parsed.param_nals[1], [0x68, 0xEB]);

        // Length prefix `00 00 01 03` (259 bytes) resembles an Annex B start code.
        let mut pkt = vec![0, 0, 1, 3, 0x41];
        pkt.extend(std::iter::repeat_n(0x55_u8, 258));
        let nals = parsed.split_packet(&pkt).expect("split length-prefixed");
        assert_eq!(nals.len(), 1);
        assert_eq!(nals[0].len(), 259);
        assert_eq!(nals[0][0], 0x41);

        // Malformed avcC records must return InvalidBitstream, never panic.
        for bad in [
            vec![1_u8, 0x64],
            vec![2, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 1, 0x67],
            vec![1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 200, 0x67],
            vec![1, 0x64, 0, 0x1F, 0xFF, 0xE0],
            vec![1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 0, 1, 0, 1, 0x68],
        ] {
            assert!(
                matches!(
                    H264Extradata::parse(&bad),
                    Err(CodecError::InvalidBitstream(_))
                ),
                "expected InvalidBitstream for {bad:?}"
            );
        }
    }

    #[test]
    fn fuzz_malformed_nals_never_panic() {
        let mut seed = 0x517C_C1B7_2722_0A95_u64;
        let mut next = || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut sps_table: [Option<Sps>; 32] = std::array::from_fn(|_| None);
        let mut pps_table: [Option<Pps>; 256] = std::array::from_fn(|_| None);
        for case in 0..512 {
            let len = (next() % 128) as usize;
            let mut buf: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if !buf.is_empty() {
                buf[0] = match case % 4 {
                    0 => 0x67, // SPS
                    1 => 0x68, // PPS
                    2 => 0x65, // IDR slice
                    _ => 0x41, // non-IDR slice
                };
            }
            if let Ok(sps) = Sps::parse(&buf) {
                let id = usize::from(sps.sps_id);
                sps_table[id] = Some(sps);
            }
            if let Ok(pps) = Pps::parse(&buf, &sps_table) {
                let id = usize::from(pps.pps_id);
                pps_table[id] = Some(pps);
            }
            let _ = SliceHeader::parse(&buf, &sps_table, &pps_table);
            let _ = split_annexb_nals(&buf);
            let _ = H264Extradata::parse(&buf);
        }
    }

    struct RbspWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits_in_cur: u8,
    }

    impl RbspWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                bits_in_cur: 0,
            }
        }

        fn push_bit(&mut self, bit: u8) {
            self.cur = (self.cur << 1) | (bit & 1);
            self.bits_in_cur += 1;
            if self.bits_in_cur == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits_in_cur = 0;
            }
        }

        fn push_bits(&mut self, val: u32, count: u32) {
            for shift in (0..count).rev() {
                self.push_bit(((val >> shift) & 1) as u8);
            }
        }

        fn push_ue(&mut self, val: u32) {
            let code_num = u64::from(val) + 1;
            let bit_len = 64 - code_num.leading_zeros();
            let leading_zeros = bit_len - 1;
            for _ in 0..leading_zeros {
                self.push_bit(0);
            }
            for shift in (0..bit_len).rev() {
                self.push_bit(((code_num >> shift) & 1) as u8);
            }
        }

        fn push_se(&mut self, val: i32) {
            let ue = if val <= 0 {
                ((-i64::from(val)) * 2) as u32
            } else {
                (i64::from(val) * 2 - 1) as u32
            };
            self.push_ue(ue);
        }

        /// Appends RBSP trailing bits and wraps with NAL header + emulation prevention bytes.
        fn into_nal(mut self, nal_header: u8) -> Vec<u8> {
            self.push_bit(1);
            while self.bits_in_cur != 0 {
                self.push_bit(0);
            }
            let mut nal = Vec::with_capacity(1 + self.bytes.len() + 8);
            nal.push(nal_header);
            let mut zeros = 0_usize;
            for b in self.bytes {
                if zeros >= 2 && b <= 3 {
                    nal.push(0x03);
                    zeros = 0;
                }
                nal.push(b);
                if b == 0 {
                    zeros += 1;
                } else {
                    zeros = 0;
                }
            }
            nal
        }
    }

    fn build_valid_sps_pps() -> ([Option<Sps>; 32], [Option<Pps>; 256]) {
        // Minimal valid Baseline SPS: log2_max_frame_num_minus4=0 (MaxPicNum=16), max_num_ref_frames=2.
        let mut sps_w = RbspWriter::new();
        sps_w.push_bits(66, 8); // profile_idc = Baseline
        sps_w.push_bits(0xC0, 8); // constraint_set0_flag | constraint_set1_flag
        sps_w.push_bits(30, 8); // level_idc = 3.0
        sps_w.push_ue(0); // seq_parameter_set_id
        sps_w.push_ue(0); // log2_max_frame_num_minus4 => MaxFrameNum = 16
        sps_w.push_ue(0); // pic_order_cnt_type = 0
        sps_w.push_ue(0); // log2_max_pic_order_cnt_lsb_minus4
        sps_w.push_ue(2); // max_num_ref_frames = 2
        sps_w.push_bit(0); // gaps_in_frame_num_value_allowed_flag
        sps_w.push_ue(0); // pic_width_in_mbs_minus1 (16px)
        sps_w.push_ue(0); // pic_height_in_map_units_minus1 (16px)
        sps_w.push_bit(1); // frame_mbs_only_flag
        sps_w.push_bit(1); // direct_8x8_inference_flag
        sps_w.push_bit(0); // frame_cropping_flag
        sps_w.push_bit(0); // vui_parameters_present_flag
        let sps_nal = sps_w.into_nal(0x67);
        let sps = Sps::parse(&sps_nal).expect("synthetic SPS must parse");
        assert_eq!(sps.max_frame_num(), 16);
        assert_eq!(sps.max_num_ref_frames, 2);

        let mut sps_table: [Option<Sps>; 32] = std::array::from_fn(|_| None);
        sps_table[0] = Some(sps);

        // Minimal valid PPS referencing sps_id=0.
        let mut pps_w = RbspWriter::new();
        pps_w.push_ue(0); // pic_parameter_set_id
        pps_w.push_ue(0); // seq_parameter_set_id
        pps_w.push_bit(0); // entropy_coding_mode_flag (CAVLC)
        pps_w.push_bit(0); // bottom_field_pic_order_in_frame_present_flag
        pps_w.push_ue(0); // num_slice_groups_minus1
        pps_w.push_ue(0); // num_ref_idx_l0_default_active_minus1
        pps_w.push_ue(0); // num_ref_idx_l1_default_active_minus1
        pps_w.push_bit(0); // weighted_pred_flag
        pps_w.push_bits(0, 2); // weighted_bipred_idc
        pps_w.push_se(0); // pic_init_qp_minus26
        pps_w.push_se(0); // pic_init_qs_minus26
        pps_w.push_se(0); // chroma_qp_index_offset
        pps_w.push_bit(0); // deblocking_filter_control_present_flag
        pps_w.push_bit(0); // constrained_intra_pred_flag
        pps_w.push_bit(0); // redundant_pic_cnt_present_flag
        let pps_nal = pps_w.into_nal(0x68);
        let pps = Pps::parse(&pps_nal, &sps_table).expect("synthetic PPS must parse");

        let mut pps_table: [Option<Pps>; 256] = std::array::from_fn(|_| None);
        pps_table[0] = Some(pps);
        (sps_table, pps_table)
    }

    fn build_p_slice_nal(rplm: &[(u32, u32)], mmco: &[(u32, &[u32])]) -> Vec<u8> {
        let mut w = RbspWriter::new();
        w.push_ue(0); // first_mb_in_slice
        w.push_ue(0); // slice_type = P (0)
        w.push_ue(0); // pic_parameter_set_id
        w.push_bits(1, 4); // frame_num = 1 (4 bits for log2_max_frame_num_minus4=0)
        w.push_bits(2, 4); // pic_order_cnt_lsb = 2
        w.push_bit(0); // num_ref_idx_active_override_flag
        if rplm.is_empty() {
            w.push_bit(0); // ref_pic_list_modification_flag_l0 = 0
        } else {
            w.push_bit(1); // ref_pic_list_modification_flag_l0 = 1
            for &(idc, arg) in rplm {
                w.push_ue(idc);
                w.push_ue(arg);
            }
            w.push_ue(3); // end RPLM
        }
        if mmco.is_empty() {
            w.push_bit(0); // adaptive_ref_pic_marking_mode_flag = 0
        } else {
            w.push_bit(1); // adaptive_ref_pic_marking_mode_flag = 1
            for &(op, args) in mmco {
                w.push_ue(op);
                for &a in args {
                    w.push_ue(a);
                }
            }
            w.push_ue(0); // end MMCO
        }
        w.push_se(0); // slice_qp_delta
        w.into_nal(0x41) // nal_ref_idc=2, nal_unit_type=1 (non-IDR coded slice)
    }

    #[test]
    fn rejects_oversized_rplm_and_mmco_values_without_panic() {
        let (sps_table, pps_table) = build_valid_sps_pps();
        let sps = sps_table[0].as_ref().unwrap();

        // Control: identical P-slice with in-range RPLM & MMCO parses cleanly.
        let valid_nal = build_p_slice_nal(
            &[(0, 0), (1, 15), (2, 1)],
            &[(1, &[0]), (2, &[1]), (3, &[15, 1]), (4, &[2]), (6, &[1])],
        );
        let parsed = SliceHeader::parse(&valid_nal, &sps_table, &pps_table)
            .expect("valid boundary RPLM/MMCO slice must parse");
        assert_eq!(parsed.ref_pic_list_mod_l0.len(), 3);
        assert_eq!(parsed.mmco_ops.len(), 5);

        // Out-of-spec RPLM values (including 0x7FFF_FFFF that previously overflowed `diff as i32 + 1`).
        let bad_rplm_cases: &[(&str, &[(u32, u32)])] = &[
            ("RPLM idc=0 diff=0x7FFF_FFFF", &[(0, 0x7FFF_FFFF)]),
            ("RPLM idc=0 diff=MaxPicNum", &[(0, 16)]),
            ("RPLM idc=1 diff=0x7FFF_FFFF", &[(1, 0x7FFF_FFFF)]),
            ("RPLM idc=1 diff=MaxPicNum", &[(1, 16)]),
            ("RPLM idc=2 lt==max_num_ref_frames", &[(2, 2)]),
        ];
        for &(label, rplm) in bad_rplm_cases {
            let nal = build_p_slice_nal(rplm, &[]);
            let err = SliceHeader::parse(&nal, &sps_table, &pps_table);
            assert!(
                matches!(err, Err(CodecError::InvalidBitstream(_))),
                "{label}: expected InvalidBitstream, got {err:?}"
            );
        }

        // Out-of-spec MMCO values (including 0x7FFF_FFFF).
        type MmcoSpec<'a> = (u32, &'a [u32]);
        let bad_mmco_cases: &[(&str, &[MmcoSpec<'_>])] = &[
            ("MMCO1 diff=0x7FFF_FFFF", &[(1, &[0x7FFF_FFFF])]),
            ("MMCO1 diff=MaxPicNum", &[(1, &[16])]),
            ("MMCO2 lt==max_num_ref_frames", &[(2, &[2])]),
            ("MMCO3 diff=0x7FFF_FFFF", &[(3, &[0x7FFF_FFFF, 0])]),
            ("MMCO3 lt==max_num_ref_frames", &[(3, &[0, 2])]),
            ("MMCO4 max_lt_plus1>max_num_ref_frames", &[(4, &[3])]),
            ("MMCO6 lt==max_num_ref_frames", &[(6, &[2])]),
        ];
        for &(label, mmco) in bad_mmco_cases {
            let nal = build_p_slice_nal(&[], mmco);
            let err = SliceHeader::parse(&nal, &sps_table, &pps_table);
            assert!(
                matches!(err, Err(CodecError::InvalidBitstream(_))),
                "{label}: expected InvalidBitstream, got {err:?}"
            );
        }

        // Defense-in-depth: checked arithmetic at the four DPB call sites must never panic even if
        // called directly with synthetic out-of-range SliceHeader values.
        let mut synthetic = parsed;
        synthetic.ref_pic_list_mod_l0 = vec![
            RefPicListMod::ShortTermSub(0x7FFF_FFFF),
            RefPicListMod::ShortTermAdd(0x7FFF_FFFF),
            RefPicListMod::ShortTermSub(u32::MAX),
            RefPicListMod::ShortTermAdd(u32::MAX),
        ];
        synthetic.mmco_ops = vec![
            MmcoOp::UnmarkShortTerm(0x7FFF_FFFF),
            MmcoOp::UnmarkShortTerm(u32::MAX),
            MmcoOp::ShortToLong {
                diff_pic_num_minus1: 0x7FFF_FFFF,
                long_term_frame_idx: 0,
            },
            MmcoOp::ShortToLong {
                diff_pic_num_minus1: u32::MAX,
                long_term_frame_idx: 0,
            },
        ];
        let mut dpb = H264Dpb::default();
        let _ = dpb.build_ref_lists(sps, &synthetic, 2);
        let pic = DpbPic {
            surface_slot: 0,
            frame_num: synthetic.frame_num,
            pic_num: i32::from(synthetic.frame_num),
            long_term_frame_idx: None,
            top_poc: 2,
            bottom_poc: 2,
            pts: 0,
            is_reference: true,
            is_long_term: false,
            needs_output: true,
        };
        let _ = dpb.commit_picture(sps, &synthetic, pic);

        // MMCO5 (ResetAll) with bottom_poc < top_poc must adjust current POC by min(top, bottom)
        // and set `prev_poc_lsb` to the adjusted `top_poc` (ITU-T H.264 8.2.1.1).
        let mut mmco5_dpb = H264Dpb::default();
        let mut mmco5_sh = build_p_slice_nal(&[], &[(5, &[])]);
        let mmco5_parsed =
            SliceHeader::parse(&mmco5_sh, &sps_table, &pps_table).expect("MMCO5 slice must parse");
        mmco5_sh.clear();
        let mmco5_pic = DpbPic {
            surface_slot: 0,
            frame_num: mmco5_parsed.frame_num,
            pic_num: i32::from(mmco5_parsed.frame_num),
            long_term_frame_idx: None,
            top_poc: 10,
            bottom_poc: 6,
            pts: 0,
            is_reference: true,
            is_long_term: false,
            needs_output: true,
        };
        let _ = mmco5_dpb.commit_picture(sps, &mmco5_parsed, mmco5_pic);
        assert_eq!(mmco5_dpb.prev_poc_msb, 0);
        assert_eq!(mmco5_dpb.prev_poc_lsb, 4);
        assert_eq!(
            mmco5_dpb.entries.last().map(|p| (p.top_poc, p.bottom_poc)),
            Some((4, 0))
        );
    }
}
