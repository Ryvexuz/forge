//! H.264 Annex B elementary stream encode/decode via staged LGPL `ffmpeg` (`libopenh264` +
//! `h264`) paired with a pure-Rust Annex B / SPS parser so `DecodeLimits` are enforced BEFORE
//! spawning `ffmpeg` or allocating video frame buffers.

use std::fmt;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use foundation::native::{NativeError, NativeLib, NativeLocator};

use crate::limits::DecodeLimits;
use crate::video::VideoFrame;

/// Pinned codec identifier required by `h264_library_present_and_pinned`.
pub const EXPECTED_LIBRARY_NAME: &str = "ffmpeg";
pub const EXPECTED_MAJOR_MINOR: &str = "9.1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H264Error {
    MissingLibrary(String),
    InvalidParameter(String),
    InvalidBitstream(String),
    LimitsExceeded(String),
    ProcessFailed(String),
}

impl fmt::Display for H264Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLibrary(msg) => write!(f, "H.264 library missing: {msg}"),
            Self::InvalidParameter(msg) => write!(f, "H.264 invalid parameter: {msg}"),
            Self::InvalidBitstream(msg) => write!(f, "H.264 invalid bitstream: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "H.264 DecodeLimits exceeded: {msg}"),
            Self::ProcessFailed(msg) => write!(f, "H.264 codec process failed: {msg}"),
        }
    }
}

impl std::error::Error for H264Error {}

#[cfg(windows)]
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_EXE_NAME: &str = "ffmpeg";

static CACHED_FFMPEG: OnceLock<PathBuf> = OnceLock::new();

fn resolve_ffmpeg_root_dir() -> Result<PathBuf, H264Error> {
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(manifest_dir);
        if p.is_dir() {
            match NativeLocator::discover(p) {
                Ok(loc) => {
                    return loc
                        .resolve(NativeLib::Ffmpeg)
                        .map_err(|e| H264Error::MissingLibrary(e.to_string()));
                }
                Err(NativeError::ConfigNotFound { .. }) => {}
                Err(other) => return Err(H264Error::MissingLibrary(other.to_string())),
            }
        }
    }

    let cwd = std::env::current_dir().map_err(|e| H264Error::MissingLibrary(e.to_string()))?;
    match NativeLocator::discover(&cwd) {
        Ok(loc) => loc
            .resolve(NativeLib::Ffmpeg)
            .map_err(|e| H264Error::MissingLibrary(e.to_string())),
        Err(NativeError::ConfigNotFound { .. }) => {
            if let Ok(exe) = std::env::current_exe()
                && let Some(parent) = exe.parent()
            {
                let loc = NativeLocator::discover(parent)
                    .map_err(|e| H264Error::MissingLibrary(e.to_string()))?;
                return loc
                    .resolve(NativeLib::Ffmpeg)
                    .map_err(|e| H264Error::MissingLibrary(e.to_string()));
            }
            Err(H264Error::MissingLibrary(
                "could not discover broadsword.toml for NativeLib::Ffmpeg".into(),
            ))
        }
        Err(other) => Err(H264Error::MissingLibrary(other.to_string())),
    }
}

/// Validates raw `ffmpeg -version` stdout text for pinned 9.1 / n9.1 version and zero-GPL policy.
pub fn validate_ffmpeg_version_output(stdout: &str) -> Result<String, H264Error> {
    let first_line = stdout.lines().next().unwrap_or("").trim();
    let raw_version = first_line
        .split_whitespace()
        .nth(2)
        .unwrap_or("unknown");
    let normalized = raw_version.strip_prefix('n').unwrap_or(raw_version);
    if !normalized.starts_with(EXPECTED_MAJOR_MINOR) {
        return Err(H264Error::MissingLibrary(format!(
            "ffmpeg version '{raw_version}' does not match pinned {EXPECTED_MAJOR_MINOR} / n{EXPECTED_MAJOR_MINOR}"
        )));
    }
    if stdout.contains("--enable-gpl") || stdout.contains("--enable-nonfree") {
        return Err(H264Error::MissingLibrary(
            "refusing ffmpeg binary built with --enable-gpl or --enable-nonfree".into(),
        ));
    }
    Ok(normalized.to_string())
}

/// Validates `<root>/bin/ffmpeg(.exe)` without consulting PATH or OS package managers.
pub fn resolve_ffmpeg_in_root(root_dir: &Path) -> Result<PathBuf, H264Error> {
    let candidate = root_dir.join("bin").join(FFMPEG_EXE_NAME);
    if !candidate.is_file() {
        return Err(H264Error::MissingLibrary(format!(
            "staged ffmpeg binary not found at {}",
            candidate.display()
        )));
    }
    let canonical = std::fs::canonicalize(&candidate).map_err(|e| {
        H264Error::MissingLibrary(format!(
            "failed to canonicalize {}: {e}",
            candidate.display()
        ))
    })?;
    if !canonical.is_file() {
        return Err(H264Error::MissingLibrary(format!(
            "staged ffmpeg path is not a regular file: {}",
            canonical.display()
        )));
    }
    let out = Command::new(&canonical)
        .arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| H264Error::MissingLibrary(format!("failed to invoke ffmpeg: {e}")))?;
    if !out.status.success() {
        return Err(H264Error::MissingLibrary(
            "staged ffmpeg -version exited non-zero".into(),
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _ = validate_ffmpeg_version_output(&stdout)?;
    Ok(canonical)
}

/// Discovers the manifest-pinned `ffmpeg` binary strictly via `foundation::native::NativeLocator`.
pub fn resolve_ffmpeg() -> Result<PathBuf, H264Error> {
    if let Some(cached) = CACHED_FFMPEG.get() {
        return Ok(cached.clone());
    }
    let root = resolve_ffmpeg_root_dir()?;
    let verified = resolve_ffmpeg_in_root(&root)?;
    let _ = CACHED_FFMPEG.set(verified.clone());
    Ok(verified)
}

/// Returns `(library_name, version_string)` reported by `ffmpeg -version`.
pub fn library_info() -> Result<(String, String), H264Error> {
    let exe = resolve_ffmpeg()?;
    let out = Command::new(&exe)
        .arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| H264Error::MissingLibrary(e.to_string()))?;
    if !out.status.success() {
        return Err(H264Error::MissingLibrary("ffmpeg -version exited non-zero".into()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let version = validate_ffmpeg_version_output(&text)?;
    Ok((EXPECTED_LIBRARY_NAME.to_string(), version))
}

/// Iterates Annex B NAL unit slices (stripping 3- or 4-byte start codes).
fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0_usize;
    while i + 2 < data.len() {
        if i + 3 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            starts.push((i, i + 4));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].1;
        let nal_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if nal_start < nal_end {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    nals
}

fn strip_emulation_prevention(nal: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut i = 0;
    while i < nal.len() {
        if i + 2 < nal.len() && nal[i] == 0 && nal[i + 1] == 0 && nal[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            i += 3;
        } else {
            rbsp.push(nal[i]);
            i += 1;
        }
    }
    rbsp
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        if byte_idx >= self.bytes.len() {
            return None;
        }
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some(u32::from((self.bytes[byte_idx] >> shift) & 1))
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0_u32;
        for _ in 0..n {
            v = (v << 1) | self.read_bit()?;
        }
        Some(v)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0_usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let tail = self.read_bits(zeros)?;
        (1_u32.checked_shl(zeros as u32)? - 1).checked_add(tail)
    }

    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let val = ue.div_ceil(2) as i32;
        Some(if ue & 1 == 1 { val } else { -val })
    }
}

fn parse_sps_dimensions(sps_nal: &[u8]) -> Option<(u32, u32)> {
    let rbsp = strip_emulation_prevention(sps_nal);
    if rbsp.len() < 4 {
        return None;
    }
    let profile_idc = rbsp[1];
    let mut br = BitReader::new(&rbsp[4..]);
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1_u32;
    let mut separate_colour_plane_flag = 0_u32;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane_flag = br.read_bit()?;
        }
        let _bit_depth_luma_minus8 = br.read_ue()?;
        let _bit_depth_chroma_minus8 = br.read_ue()?;
        let _qpprime_y_zero_transform_bypass_flag = br.read_bit()?;
        let seq_scaling_matrix_present_flag = br.read_bit()?;
        if seq_scaling_matrix_present_flag == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last_scale = 8_i32;
                    let mut next_scale = 8_i32;
                    for _ in 0..size {
                        if next_scale != 0 {
                            let delta = br.read_se()?;
                            next_scale = (last_scale + delta + 256) % 256;
                        }
                        last_scale = if next_scale == 0 { last_scale } else { next_scale };
                    }
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = br.read_ue()?;
    let pic_order_cnt_type = br.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = br.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero_flag = br.read_bit()?;
        let _offset_for_non_ref_pic = br.read_se()?;
        let _offset_for_top_to_bottom_field = br.read_se()?;
        let num_ref = br.read_ue()?;
        if num_ref > 255 {
            return None;
        }
        for _ in 0..num_ref {
            let _ = br.read_se()?;
        }
    }

    let _max_num_ref_frames = br.read_ue()?;
    let _gaps_in_frame_num_allowed = br.read_bit()?;
    let pic_width_in_mbs_minus1 = br.read_ue()?;
    let pic_height_in_map_units_minus1 = br.read_ue()?;
    let frame_mbs_only_flag = br.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field_flag = br.read_bit()?;
    }
    let _direct_8x8_inference_flag = br.read_bit()?;
    let frame_cropping_flag = br.read_bit()?;

    let mut width = pic_width_in_mbs_minus1.checked_add(1)?.checked_mul(16)?;
    let mut height = pic_height_in_map_units_minus1
        .checked_add(1)?
        .checked_mul(2 - frame_mbs_only_flag)?
        .checked_mul(16)?;

    if frame_cropping_flag == 1 {
        let left = br.read_ue()?;
        let right = br.read_ue()?;
        let top = br.read_ue()?;
        let bottom = br.read_ue()?;
        let chroma_array_type = if separate_colour_plane_flag == 0 {
            chroma_format_idc
        } else {
            0
        };
        let (crop_unit_x, crop_unit_y) = match chroma_array_type {
            0 => (1, 2 - frame_mbs_only_flag),
            1 => (2, 2 * (2 - frame_mbs_only_flag)),
            2 => (2, 2 - frame_mbs_only_flag),
            3 => (1, 2 - frame_mbs_only_flag),
            _ => return None,
        };
        width = width.checked_sub(left.checked_add(right)?.checked_mul(crop_unit_x)?)?;
        height = height.checked_sub(top.checked_add(bottom)?.checked_mul(crop_unit_y)?)?;
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Extracts `(width, height)` from the first valid SPS NAL unit and checks for PPS presence.
pub fn parse_annexb_dimensions(annexb: &[u8]) -> Result<(u32, u32), H264Error> {
    if annexb.len() < 8 {
        return Err(H264Error::InvalidBitstream("Annex B stream shorter than 8 bytes".into()));
    }
    let nals = split_annex_b_nals(annexb);
    if nals.is_empty() {
        return Err(H264Error::InvalidBitstream("no Annex B NAL start codes found".into()));
    }
    let mut dims: Option<(u32, u32)> = None;
    let mut has_pps = false;
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let nal_type = nal[0] & 0x1F;
        if nal_type == 7 && dims.is_none() {
            dims = parse_sps_dimensions(nal);
        } else if nal_type == 8 {
            has_pps = true;
        }
    }
    let (w, h) = dims.ok_or_else(|| H264Error::InvalidBitstream("missing or invalid SPS NAL".into()))?;
    if !has_pps {
        return Err(H264Error::InvalidBitstream("missing PPS NAL".into()));
    }
    Ok((w, h))
}

/// Encodes `frames` (planar YUV 4:2:0) into an Annex B H.264 elementary stream via staged LGPL `ffmpeg` (`libopenh264`).
pub fn encode_h264_annexb(
    frames: &[VideoFrame],
    bitrate_kbps: u32,
    fps: u32,
) -> Result<Vec<u8>, H264Error> {
    if frames.is_empty() || bitrate_kbps == 0 || fps == 0 {
        return Err(H264Error::InvalidParameter(
            "frames, bitrate_kbps, and fps must be > 0".into(),
        ));
    }
    let w = frames[0].width;
    let h = frames[0].height;
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err(H264Error::InvalidParameter(format!(
            "H.264 YUV420p requires non-zero even dimensions, got {w}x{h}"
        )));
    }
    for (idx, fr) in frames.iter().enumerate() {
        if fr.width != w || fr.height != h || !fr.is_valid_layout() {
            return Err(H264Error::InvalidParameter(format!(
                "frame {idx} dimension/layout mismatch (expected {w}x{h})"
            )));
        }
    }

    let exe = resolve_ffmpeg()?;
    let mut child = Command::new(&exe)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s:v",
            &format!("{w}x{h}"),
            "-r",
            &fps.to_string(),
            "-i",
            "pipe:0",
            "-c:v",
            "libopenh264",
            "-rc_mode",
            "bitrate",
            "-g",
            "30",
            "-b:v",
            &format!("{bitrate_kbps}k"),
            "-pix_fmt",
            "yuv420p",
            "-f",
            "h264",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| H264Error::ProcessFailed(format!("failed to spawn ffmpeg encode: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| H264Error::ProcessFailed("missing child stdin".into()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| H264Error::ProcessFailed("missing child stdout".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| H264Error::ProcessFailed("missing child stderr".into()))?;

    let err_handle = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stderr.read_to_end(&mut s);
        s
    });
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });

    for fr in frames {
        if stdin.write_all(&fr.y).is_err()
            || stdin.write_all(&fr.u).is_err()
            || stdin.write_all(&fr.v).is_err()
        {
            break;
        }
    }
    drop(stdin);

    let status = child
        .wait()
        .map_err(|e| H264Error::ProcessFailed(format!("wait failed: {e}")))?;
    let bit_out = out_handle.join().unwrap_or_default();
    let err_out = err_handle.join().unwrap_or_default();

    if !status.success() || bit_out.is_empty() {
        return Err(H264Error::ProcessFailed(format!(
            "ffmpeg H.264 encode failed ({status}): {}",
            String::from_utf8_lossy(&err_out).trim()
        )));
    }
    Ok(bit_out)
}

/// Streaming `ffmpeg` H.264 decoder holding zero-allocation frame readback across frames.
pub struct H264Decoder {
    width: u32,
    height: u32,
    y_len: usize,
    c_len: usize,
    max_frames: u64,
    decoded_count: usize,
    child: Child,
    reader: BufReader<ChildStdout>,
    in_handle: JoinHandle<()>,
    err_handle: JoinHandle<Vec<u8>>,
}

impl H264Decoder {
    /// Validates Annex B SPS/PPS against `limits` BEFORE spawning `ffmpeg`, and opens the decode pipe.
    pub fn open(annexb: Arc<[u8]>, limits: &DecodeLimits) -> Result<Self, H264Error> {
        let (w, h) = parse_annexb_dimensions(&annexb)?;
        limits
            .check_dimensions(w, h, 4)
            .map_err(H264Error::LimitsExceeded)?;
        if annexb.len() > limits.max_bytes {
            return Err(H264Error::LimitsExceeded(format!(
                "Annex B stream {} bytes exceeds max_bytes {}",
                annexb.len(),
                limits.max_bytes
            )));
        }

        let y_len = (w as usize) * (h as usize);
        let (cw, ch) = VideoFrame::chroma_dimensions(w, h);
        let c_len = (cw as usize) * (ch as usize);

        let exe = resolve_ffmpeg()?;
        let mut child = Command::new(&exe)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-threads",
                "6",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| H264Error::ProcessFailed(format!("failed to spawn ffmpeg decode: {e}")))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| H264Error::ProcessFailed("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| H264Error::ProcessFailed("missing child stdout".into()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| H264Error::ProcessFailed("missing child stderr".into()))?;

        let err_handle = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = stderr.read_to_end(&mut s);
            s
        });
        let in_handle = std::thread::spawn(move || {
            let _ = stdin.write_all(&annexb);
            drop(stdin);
        });

        Ok(Self {
            width: w,
            height: h,
            y_len,
            c_len,
            max_frames: limits.max_frames,
            decoded_count: 0,
            child,
            reader: BufReader::with_capacity(16 * 1024 * 1024, stdout),
            in_handle,
            err_handle,
        })
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Reads the next decoded frame directly into `frame`'s preallocated `y`/`u`/`v` vectors.
    /// Returns `Ok(true)` if a frame was read, `Ok(false)` on clean EOF.
    pub fn next_frame_into(&mut self, frame: &mut VideoFrame) -> Result<bool, H264Error> {
        frame.width = self.width;
        frame.height = self.height;
        frame.y.resize(self.y_len, 0);
        frame.u.resize(self.c_len, 0);
        frame.v.resize(self.c_len, 0);

        fn read_exact_or_eof(r: &mut BufReader<ChildStdout>, dst: &mut [u8]) -> std::io::Result<usize> {
            let mut filled = 0_usize;
            while filled < dst.len() {
                match r.read(&mut dst[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => return Err(e),
                }
            }
            Ok(filled)
        }

        let n_y = read_exact_or_eof(&mut self.reader, &mut frame.y)
            .map_err(|e| H264Error::ProcessFailed(e.to_string()))?;
        if n_y < self.y_len {
            return Ok(false);
        }
        let n_u = read_exact_or_eof(&mut self.reader, &mut frame.u)
            .map_err(|e| H264Error::ProcessFailed(e.to_string()))?;
        let n_v = read_exact_or_eof(&mut self.reader, &mut frame.v)
            .map_err(|e| H264Error::ProcessFailed(e.to_string()))?;
        if n_u + n_v < self.c_len * 2 {
            return Ok(false);
        }
        if (self.decoded_count as u64) >= self.max_frames {
            return Err(H264Error::LimitsExceeded(format!(
                "decoded frame count exceeds max_frames {}",
                self.max_frames
            )));
        }
        frame.pts = self.decoded_count as i64;
        self.decoded_count += 1;
        Ok(true)
    }

    pub fn finish(mut self) -> Result<usize, H264Error> {
        drop(self.reader);
        let _ = self.in_handle.join();
        let status = self
            .child
            .wait()
            .map_err(|e| H264Error::ProcessFailed(format!("wait failed: {e}")))?;
        let err_out = self.err_handle.join().unwrap_or_default();
        if self.decoded_count == 0 {
            return Err(H264Error::InvalidBitstream(format!(
                "H.264 decode produced 0 frames ({status}): {}",
                String::from_utf8_lossy(&err_out).trim()
            )));
        }
        Ok(self.decoded_count)
    }
}

/// Decodes all frames of an Annex B stream after verifying SPS/PPS dimensions against `limits`.
pub fn decode_h264_annexb(annexb: &[u8], limits: &DecodeLimits) -> Result<Vec<VideoFrame>, H264Error> {
    let mut frames = Vec::new();
    decode_h264_stream(annexb, limits, |frame| {
        frames.push(frame);
        Ok(())
    })?;
    Ok(frames)
}

/// Streams decoded YUV 4:2:0 frames sequentially through `on_frame`, holding one frame buffer
/// in flight instead of materializing an entire multi-gigabyte raw 4K clip at once.
pub fn decode_h264_stream<F>(
    annexb: &[u8],
    limits: &DecodeLimits,
    mut on_frame: F,
) -> Result<usize, H264Error>
where
    F: FnMut(VideoFrame) -> Result<(), H264Error>,
{
    decode_h264_stream_reused(annexb, limits, &mut |frame| on_frame(frame.clone()))
}

/// Zero-per-frame-allocation streaming H.264 decoder: reuses a single `VideoFrame` across
/// all decoded frames so 4K real-time playback avoids gigabytes of heap churn.
pub fn decode_h264_stream_reused<F>(
    annexb: &[u8],
    limits: &DecodeLimits,
    on_frame: &mut F,
) -> Result<usize, H264Error>
where
    F: FnMut(&VideoFrame) -> Result<(), H264Error>,
{
    let arc: Arc<[u8]> = Arc::from(annexb);
    let mut dec = H264Decoder::open(arc, limits)?;
    let (w, h) = dec.dimensions();
    let y_len = (w as usize) * (h as usize);
    let (cw, ch) = VideoFrame::chroma_dimensions(w, h);
    let c_len = (cw as usize) * (ch as usize);
    let mut frame = VideoFrame {
        width: w,
        height: h,
        y: vec![0_u8; y_len],
        u: vec![0_u8; c_len],
        v: vec![0_u8; c_len],
        pts: 0,
    };
    while dec.next_frame_into(&mut frame)? {
        on_frame(&frame)?;
    }
    dec.finish()
}
