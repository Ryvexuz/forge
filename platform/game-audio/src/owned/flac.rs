//! Native FLAC decoder: STREAMINFO, frames, LPC/fixed predictors, Rice residuals.
//!
//! Samples come out as interleaved `f32` in the same scale Symphonia uses, so
//! a lossless file matches sample for sample. Seeking uses the SEEKTABLE when
//! the file has one, otherwise it walks frames from the start.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use super::bits::{MsbBits, crc8_flac, crc16_flac};
use crate::error::AudioError;
use crate::limits::AudioLimits;

fn damaged(msg: &str) -> AudioError {
    AudioError::DamagedFile(msg.into())
}

fn unsupported(msg: &str) -> AudioError {
    AudioError::UnsupportedFormat(msg.into())
}

#[derive(Clone, Debug)]
struct StreamInfo {
    max_block: u16,
    sample_rate: u32,
    channels: u16,
    bits: u16,
    total_samples: u64,
}

#[derive(Clone, Copy, Debug)]
struct SeekPoint {
    sample: u64,
    offset: u64,
}

pub struct FlacReader {
    file: File,
    info: StreamInfo,
    seeks: Vec<SeekPoint>,
    audio_start: u64,
    at: u64,
    /// First sample of the block sitting in `pending`.
    block_at: u64,
    ended: bool,
    pending: Vec<f32>,
    pending_at: usize,
}

impl FlacReader {
    pub fn open(mut file: File, limits: &AudioLimits) -> Result<Self, AudioError> {
        file.rewind_to_start()?;
        let mut magic = [0u8; 4];
        file.read_exact(&mut magic)
            .map_err(|_| damaged("the sound file ends too early"))?;
        if &magic != b"fLaC" {
            return Err(damaged("not a FLAC file"));
        }
        let mut info = None;
        let mut seeks = Vec::new();
        loop {
            let mut hdr = [0u8; 4];
            file.read_exact(&mut hdr)
                .map_err(|_| damaged("the sound file ends too early"))?;
            let last = hdr[0] & 0x80 != 0;
            let kind = hdr[0] & 0x7f;
            let len = u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]) as usize;
            if len > 16 * 1024 * 1024 {
                return Err(damaged("a FLAC metadata block is too large"));
            }
            let mut body = vec![0u8; len];
            file.read_exact(&mut body)
                .map_err(|_| damaged("the sound file ends too early"))?;
            match kind {
                0 => info = Some(parse_streaminfo(&body)?),
                3 => seeks = parse_seektable(&body)?,
                _ => {}
            }
            if last {
                break;
            }
        }
        let info = info.ok_or_else(|| damaged("FLAC file has no STREAMINFO"))?;
        limits.check_format(info.sample_rate, info.channels)?;
        if info.bits == 0 || info.bits > 32 {
            return Err(unsupported(
                "FLAC sample size is not one this decoder reads",
            ));
        }
        let audio_start = file
            .stream_position()
            .map_err(|e| AudioError::Io(e.to_string()))?;
        Ok(Self {
            file,
            info,
            seeks,
            audio_start,
            at: 0,
            block_at: 0,
            ended: false,
            pending: Vec::new(),
            pending_at: 0,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.info.channels
    }

    pub fn length(&self) -> Option<u64> {
        if self.info.total_samples == 0 {
            None
        } else {
            Some(self.info.total_samples)
        }
    }

    pub fn at(&self) -> u64 {
        self.at
    }

    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        if self.pending_at < self.pending.len() {
            return Ok(self.take_pending(out));
        }
        if self.ended {
            return Ok(0);
        }
        match self.decode_frame()? {
            None => {
                self.ended = true;
                if let Some(n) = self.length()
                    && self.at < n
                {
                    return Err(damaged("the sound file ends too early"));
                }
                Ok(0)
            }
            Some(frames) => {
                self.pending_at = 0;
                let got = self.take_pending(out);
                debug_assert_eq!(got, frames);
                Ok(got)
            }
        }
    }

    fn take_pending(&mut self, out: &mut Vec<f32>) -> usize {
        let ch = usize::from(self.info.channels);
        let left = (self.pending.len() - self.pending_at) / ch;
        out.extend_from_slice(&self.pending[self.pending_at..]);
        self.pending.clear();
        self.pending_at = 0;
        self.at += left as u64;
        left
    }

    pub fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        let frame = self.length().map_or(frame, |n| frame.min(n));
        self.pending.clear();
        self.pending_at = 0;
        self.ended = self.length() == Some(frame);
        if self.ended {
            self.at = frame;
            return Ok(());
        }
        let start = self.seek_offset(frame);
        self.file
            .seek(SeekFrom::Start(start))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        // Walk frames until the target sits inside the next decoded block.
        // The frame header names the first sample, so a SEEKTABLE jump does
        // not have to start counting from zero.
        loop {
            match self.decode_frame()? {
                None => {
                    self.at = self.length().unwrap_or(self.at);
                    self.ended = true;
                    return Ok(());
                }
                Some(frames) => {
                    let start = self.block_at;
                    let end = start + frames as u64;
                    if frame < end {
                        let skip = (frame.saturating_sub(start) as usize)
                            * usize::from(self.info.channels);
                        self.pending_at = skip;
                        self.at = frame;
                        return Ok(());
                    }
                    self.pending.clear();
                    self.at = end;
                }
            }
        }
    }

    fn seek_offset(&self, frame: u64) -> u64 {
        let mut best = self.audio_start;
        for p in &self.seeks {
            if p.sample <= frame
                && p.offset != u64::MAX
                && let Some(offset) = self.audio_start.checked_add(p.offset)
            {
                best = offset;
            }
        }
        best
    }

    fn decode_frame(&mut self) -> Result<Option<usize>, AudioError> {
        let mut header = Vec::with_capacity(16);
        // Find the next frame sync. A well-formed file is already aligned.
        loop {
            let mut b = [0u8; 1];
            match self.file.read(&mut b) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                Err(e) => return Err(AudioError::Io(e.to_string())),
            }
            header.push(b[0]);
            if header.len() >= 2 {
                let sync = u16::from_be_bytes([header[header.len() - 2], header[header.len() - 1]]);
                if sync & 0xfffe == 0xfff8 {
                    header = vec![header[header.len() - 2], header[header.len() - 1]];
                    break;
                }
                if header.len() > 65536 {
                    return Err(damaged("FLAC frame sync was not found"));
                }
            }
        }
        // Read the rest of a maximum-size header, then parse.
        let mut rest = [0u8; 16];
        let n = self
            .file
            .read(&mut rest)
            .map_err(|e| AudioError::Io(e.to_string()))?;
        header.extend_from_slice(&rest[..n]);
        let parsed = parse_frame_header(&header, &self.info)?;
        self.block_at = parsed.first_sample;
        // Rewind unused header bytes.
        let unused = header.len() - parsed.header_len;
        if unused > 0 {
            self.file
                .seek(SeekFrom::Current(-(unused as i64)))
                .map_err(|e| AudioError::Io(e.to_string()))?;
        }
        // Frame length is not stored. Read until the subframe decode and CRC
        // succeed, then put unused bytes back.
        let mut body = header[..parsed.header_len].to_vec();
        let mut chunk = vec![0u8; 4096];
        let used = loop {
            match decode_frame_body(&body, &parsed, &self.info, &mut self.pending) {
                Ok(n) => break n,
                Err(err) => {
                    let got = self
                        .file
                        .read(&mut chunk)
                        .map_err(|e| AudioError::Io(e.to_string()))?;
                    if got == 0 {
                        return Err(err);
                    }
                    body.extend_from_slice(&chunk[..got]);
                    if body.len() > 8 * 1024 * 1024 {
                        return Err(damaged("a FLAC frame is too large"));
                    }
                }
            }
        };
        let leftover = body.len() - used;
        if leftover > 0 {
            self.file
                .seek(SeekFrom::Current(-(leftover as i64)))
                .map_err(|e| AudioError::Io(e.to_string()))?;
        }
        Ok(Some(parsed.block_size as usize))
    }
}

trait RewindStart {
    fn rewind_to_start(&mut self) -> Result<(), AudioError>;
}

impl RewindStart for File {
    fn rewind_to_start(&mut self) -> Result<(), AudioError> {
        self.seek(SeekFrom::Start(0))
            .map(|_| ())
            .map_err(|e| AudioError::Io(e.to_string()))
    }
}

fn parse_streaminfo(body: &[u8]) -> Result<StreamInfo, AudioError> {
    if body.len() < 34 {
        return Err(damaged("FLAC STREAMINFO is truncated"));
    }
    let max_block = u16::from_be_bytes([body[2], body[3]]);
    let sample_rate =
        (u32::from(body[10]) << 12) | (u32::from(body[11]) << 4) | (u32::from(body[12]) >> 4);
    let channels = u16::from((body[12] >> 1) & 0x07) + 1;
    let bits = (u16::from(body[12] & 1) << 4) | u16::from(body[13] >> 4);
    let bits = bits + 1;
    let total_samples = (u64::from(body[13] & 0x0f) << 32)
        | (u64::from(body[14]) << 24)
        | (u64::from(body[15]) << 16)
        | (u64::from(body[16]) << 8)
        | u64::from(body[17]);
    if sample_rate == 0 || channels == 0 {
        return Err(damaged("FLAC STREAMINFO has no rate or channels"));
    }
    Ok(StreamInfo {
        max_block,
        sample_rate,
        channels,
        bits,
        total_samples,
    })
}

fn parse_seektable(body: &[u8]) -> Result<Vec<SeekPoint>, AudioError> {
    if !body.len().is_multiple_of(18) {
        return Err(damaged("FLAC SEEKTABLE is truncated"));
    }
    let mut out = Vec::new();
    for chunk in body.as_chunks::<18>().0 {
        let sample = u64::from_be_bytes(chunk[0..8].try_into().unwrap());
        let offset = u64::from_be_bytes(chunk[8..16].try_into().unwrap());
        if sample != u64::MAX {
            out.push(SeekPoint { sample, offset });
        }
    }
    Ok(out)
}

struct FrameHeader {
    header_len: usize,
    block_size: u32,
    channels: u16,
    bits: u16,
    assignment: u8,
    first_sample: u64,
}

fn parse_frame_header(data: &[u8], info: &StreamInfo) -> Result<FrameHeader, AudioError> {
    let mut bits = MsbBits::new(data);
    let sync = bits.read(14)?;
    if sync != 0x3ffe {
        return Err(damaged("FLAC frame sync is wrong"));
    }
    if bits.read(1)? != 0 {
        return Err(damaged("FLAC reserved bit is set"));
    }
    let variable = bits.read(1)? != 0;
    let bs_code = bits.read(4)?;
    let sr_code = bits.read(4)?;
    let assignment = bits.read(4)? as u8;
    let ss_code = bits.read(3)?;
    if bits.read(1)? != 0 {
        return Err(damaged("FLAC reserved bit is set"));
    }
    let number = read_utf8_u64(&mut bits)?;
    let block_size = match bs_code {
        0 => return Err(damaged("FLAC block size is reserved")),
        1 => 192,
        2..=5 => 576u32 << (bs_code - 2),
        6 => bits.read(8)? + 1,
        7 => bits.read(16)? + 1,
        8..=15 => 256u32 << (bs_code - 8),
        _ => unreachable!(),
    };
    let sample_rate = match sr_code {
        0 => info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => bits.read(8)? * 1000,
        13 => bits.read(16)?,
        14 => bits.read(16)? * 10,
        _ => return Err(damaged("FLAC sample rate is invalid")),
    };
    let channels = if assignment < 8 {
        u16::from(assignment) + 1
    } else if assignment <= 10 {
        2
    } else {
        return Err(damaged("FLAC channel assignment is reserved"));
    };
    let bits_per = match ss_code {
        0 => info.bits,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(damaged("FLAC sample size is reserved")),
    };
    bits.align();
    let crc_at = bits.byte_pos();
    let header_len = crc_at + 1;
    if header_len > data.len() {
        return Err(damaged("FLAC frame header is truncated"));
    }
    let crc = data[crc_at];
    if crc8_flac(&data[..crc_at]) != crc {
        return Err(damaged("FLAC frame header CRC does not match"));
    }
    if sample_rate != info.sample_rate || channels != info.channels {
        return Err(unsupported(
            "the sound changes its rate or channels on the way",
        ));
    }
    let first_sample = if variable {
        number
    } else {
        // The last block may be short, so count in the stream's block size.
        let stride = if info.max_block > 0 {
            u64::from(info.max_block)
        } else {
            u64::from(block_size)
        };
        number.saturating_mul(stride)
    };
    Ok(FrameHeader {
        header_len,
        block_size,
        channels,
        bits: bits_per,
        assignment,
        first_sample,
    })
}

fn read_utf8_u64(bits: &mut MsbBits<'_>) -> Result<u64, AudioError> {
    let first = bits.read(8)? as u8;
    let extra = if first & 0x80 == 0 {
        return Ok(u64::from(first));
    } else if first & 0xe0 == 0xc0 {
        1
    } else if first & 0xf0 == 0xe0 {
        2
    } else if first & 0xf8 == 0xf0 {
        3
    } else if first & 0xfc == 0xf8 {
        4
    } else if first & 0xfe == 0xfc {
        5
    } else if first == 0xfe {
        6
    } else {
        return Err(damaged("FLAC frame number is not valid UTF-8"));
    };
    let mut v = u64::from(first & (0x7f >> extra));
    for _ in 0..extra {
        let b = bits.read(8)? as u8;
        if b & 0xc0 != 0x80 {
            return Err(damaged("FLAC frame number is not valid UTF-8"));
        }
        v = (v << 6) | u64::from(b & 0x3f);
    }
    Ok(v)
}

fn decode_frame_body(
    data: &[u8],
    hdr: &FrameHeader,
    info: &StreamInfo,
    out: &mut Vec<f32>,
) -> Result<usize, AudioError> {
    let mut bits = MsbBits::new(data);
    bits.skip(hdr.header_len * 8)?;
    let ch = usize::from(hdr.channels);
    let n = hdr.block_size as usize;
    let mut planes = vec![vec![0i32; n]; ch];
    for (c, plane) in planes.iter_mut().enumerate() {
        let bps = channel_bits(hdr, c);
        decode_subframe(&mut bits, plane, bps)?;
    }
    bits.align();
    let end = bits.byte_pos();
    if end + 2 > data.len() {
        return Err(damaged("the sound file ends too early"));
    }
    let crc = u16::from_be_bytes([data[end], data[end + 1]]);
    if crc16_flac(&data[..end]) != crc {
        return Err(damaged("FLAC frame CRC does not match"));
    }
    undo_channel_coding(&mut planes, hdr.assignment);
    out.clear();
    out.reserve(n * ch);
    if hdr.bits == 32 {
        for i in 0..n {
            for plane in &planes {
                out.push((f64::from(plane[i]) / 2_147_483_648.0) as f32);
            }
        }
    } else {
        let scale = sample_scale(hdr.bits);
        for i in 0..n {
            for plane in &planes {
                out.push(plane[i] as f32 / scale);
            }
        }
    }
    let _ = info;
    Ok(end + 2)
}

fn sample_scale(bits: u16) -> f32 {
    match bits {
        8 => 128.0,
        12 => 2048.0,
        16 => 32_768.0,
        20 => 524_288.0,
        24 => 8_388_608.0,
        32 => 2_147_483_648.0,
        other => (1u32 << (other.saturating_sub(1))) as f32,
    }
}

fn channel_bits(hdr: &FrameHeader, c: usize) -> u16 {
    match hdr.assignment {
        8 if c == 1 => hdr.bits + 1,  // left/side: side is one bit wider
        9 if c == 0 => hdr.bits + 1,  // right/side: side first
        10 if c == 1 => hdr.bits + 1, // mid/side: side
        _ => hdr.bits,
    }
}

fn decode_subframe(bits: &mut MsbBits<'_>, out: &mut [i32], bps: u16) -> Result<(), AudioError> {
    if bits.read(1)? != 0 {
        return Err(damaged("FLAC subframe padding bit is set"));
    }
    let kind = bits.read(6)?;
    let mut wasted = 0u32;
    if bits.read(1)? == 1 {
        wasted = bits.read_unary()? + 1;
    }
    if wasted >= u32::from(bps).min(32) {
        return Err(damaged("FLAC wasted bits exceed the sample size"));
    }
    let bps = bps - wasted as u16;
    if bps == 0 || bps > 32 {
        return Err(damaged("FLAC subframe sample size is invalid"));
    }
    match kind {
        0 => {
            let v = bits.read_signed(u32::from(bps))?;
            out.fill(v);
        }
        1 => {
            for s in out.iter_mut() {
                *s = bits.read_signed(u32::from(bps))?;
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            decode_fixed(bits, out, bps, order)?;
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            decode_lpc(bits, out, bps, order)?;
        }
        _ => return Err(damaged("FLAC subframe type is reserved")),
    }
    if wasted > 0 {
        for s in out.iter_mut() {
            *s <<= wasted;
        }
    }
    Ok(())
}

fn decode_fixed(
    bits: &mut MsbBits<'_>,
    out: &mut [i32],
    bps: u16,
    order: usize,
) -> Result<(), AudioError> {
    if out.len() < order {
        return Err(damaged("FLAC fixed predictor order exceeds the block"));
    }
    for sample in out.iter_mut().take(order) {
        *sample = bits.read_signed(u32::from(bps))?;
    }
    decode_residual(bits, out, order)?;
    restore_fixed(out, order);
    Ok(())
}

fn restore_fixed(out: &mut [i32], order: usize) {
    match order {
        0 => {}
        1 => {
            for i in 1..out.len() {
                out[i] = out[i].wrapping_add(out[i - 1]);
            }
        }
        2 => {
            for i in 2..out.len() {
                out[i] = out[i]
                    .wrapping_add(out[i - 1].wrapping_mul(2))
                    .wrapping_sub(out[i - 2]);
            }
        }
        3 => {
            for i in 3..out.len() {
                out[i] = out[i]
                    .wrapping_add(out[i - 1].wrapping_mul(3))
                    .wrapping_sub(out[i - 2].wrapping_mul(3))
                    .wrapping_add(out[i - 3]);
            }
        }
        4 => {
            for i in 4..out.len() {
                out[i] = out[i]
                    .wrapping_add(out[i - 1].wrapping_mul(4))
                    .wrapping_sub(out[i - 2].wrapping_mul(6))
                    .wrapping_add(out[i - 3].wrapping_mul(4))
                    .wrapping_sub(out[i - 4]);
            }
        }
        _ => {}
    }
}

fn decode_lpc(
    bits: &mut MsbBits<'_>,
    out: &mut [i32],
    bps: u16,
    order: usize,
) -> Result<(), AudioError> {
    if order == 0 || out.len() < order {
        return Err(damaged("FLAC LPC order is invalid"));
    }
    for sample in out.iter_mut().take(order) {
        *sample = bits.read_signed(u32::from(bps))?;
    }
    let precision = bits.read(4)? + 1;
    if precision == 16 {
        return Err(damaged("FLAC LPC precision is invalid"));
    }
    let shift = bits.read_signed(5)?;
    let mut coeffs = vec![0i32; order];
    for c in &mut coeffs {
        *c = bits.read_signed(precision)?;
    }
    decode_residual(bits, out, order)?;
    for i in order..out.len() {
        let mut sum = 0i64;
        for (j, &c) in coeffs.iter().enumerate() {
            sum += i64::from(c) * i64::from(out[i - 1 - j]);
        }
        let pred = if shift >= 0 {
            (sum >> shift) as i32
        } else {
            (sum << (-shift)) as i32
        };
        out[i] = out[i].wrapping_add(pred);
    }
    Ok(())
}

fn decode_residual(
    bits: &mut MsbBits<'_>,
    out: &mut [i32],
    order: usize,
) -> Result<(), AudioError> {
    let method = bits.read(2)?;
    if method > 1 {
        return Err(damaged("FLAC residual coding method is reserved"));
    }
    let param_bits = if method == 0 { 4 } else { 5 };
    let escape = if method == 0 { 0x0f } else { 0x1f };
    let part_order = bits.read(4)?;
    let partitions = 1usize << part_order;
    if !out.len().is_multiple_of(partitions) {
        return Err(damaged(
            "FLAC residual partition size does not divide the block",
        ));
    }
    let part_len = out.len() / partitions;
    let mut at = order;
    for p in 0..partitions {
        let rice = bits.read(param_bits)?;
        let count = if p == 0 {
            part_len.saturating_sub(order)
        } else {
            part_len
        };
        if rice == escape {
            let raw = bits.read(5)?;
            for _ in 0..count {
                if at >= out.len() {
                    return Err(damaged("FLAC residual is longer than the block"));
                }
                out[at] = if raw == 0 { 0 } else { bits.read_signed(raw)? };
                at += 1;
            }
        } else {
            for _ in 0..count {
                if at >= out.len() {
                    return Err(damaged("FLAC residual is longer than the block"));
                }
                let q = bits.read_unary()?;
                let r = if rice == 0 { 0 } else { bits.read(rice)? };
                let u = (q << rice) | r;
                out[at] = zigzag(u);
                at += 1;
            }
        }
    }
    if at != out.len() {
        return Err(damaged("FLAC residual does not fill the block"));
    }
    Ok(())
}

fn zigzag(u: u32) -> i32 {
    ((u >> 1) as i32) ^ -((u & 1) as i32)
}

fn undo_channel_coding(planes: &mut [Vec<i32>], assignment: u8) {
    if planes.len() != 2 {
        return;
    }
    match assignment {
        8 => {
            // left, side -> left, right = left - side
            for i in 0..planes[0].len() {
                let left = planes[0][i];
                let side = planes[1][i];
                planes[1][i] = left.wrapping_sub(side);
            }
        }
        9 => {
            // side, right -> left = right + side, right
            for i in 0..planes[0].len() {
                let side = planes[0][i];
                let right = planes[1][i];
                planes[0][i] = right.wrapping_add(side);
            }
        }
        10 => {
            // mid, side -> left, right
            for i in 0..planes[0].len() {
                // Doubling the mid needs more than 32 bits for wide streams.
                let side = i64::from(planes[1][i]);
                let mid = (i64::from(planes[0][i]) << 1) | (side & 1);
                planes[0][i] = ((mid + side) >> 1) as i32;
                planes[1][i] = ((mid - side) >> 1) as i32;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[test]
    fn first_frame_header_crc_matches() {
        let data = std::fs::read(fixture("tune.flac")).unwrap();
        // STREAMINFO + VORBIS_COMMENT + SEEKTABLE, as inspected from the fixture.
        let info = parse_streaminfo(&data[8..42]).unwrap();
        let hdr = parse_frame_header(&data[108..124], &info).unwrap();
        assert_eq!(hdr.header_len, 6);
        assert_eq!(hdr.block_size, 4608);
        assert_eq!(hdr.channels, 2);
        assert_eq!(hdr.bits, 16);
    }

    #[test]
    fn tune_flac_has_the_expected_length() {
        let file = File::open(fixture("tune.flac")).unwrap();
        let mut reader = FlacReader::open(file, &AudioLimits::for_memory()).unwrap();
        assert_eq!(reader.sample_rate(), 48_000);
        assert_eq!(reader.channels(), 2);
        assert_eq!(reader.length(), Some(96_123));
        let mut all = Vec::new();
        while reader.read(&mut all).unwrap() > 0 {}
        assert_eq!(all.len(), 96_123 * 2);
        assert!(all.iter().all(|s| s.is_finite()));
    }

    fn stereo_info() -> StreamInfo {
        StreamInfo {
            max_block: 4096,
            sample_rate: 48_000,
            channels: 2,
            bits: 16,
            total_samples: 0,
        }
    }

    fn header(bs_code: u8, number: u8, size: &[u8]) -> Vec<u8> {
        let mut data = vec![0xff, 0xf8, bs_code << 4, 0x10, number];
        data.extend_from_slice(size);
        data.push(crc8_flac(&data));
        data
    }

    #[test]
    fn largest_block_size_does_not_overflow() {
        let hdr = parse_frame_header(&header(7, 0, &[0xff, 0xff]), &stereo_info()).unwrap();
        assert_eq!(hdr.block_size, 65_536);
    }

    #[test]
    fn short_final_block_keeps_its_position() {
        let hdr = parse_frame_header(&header(6, 3, &[99]), &stereo_info()).unwrap();
        assert_eq!(hdr.block_size, 100);
        assert_eq!(hdr.first_sample, 3 * 4096);
    }

    #[test]
    fn overflowing_seek_point_is_ignored() {
        let file = File::open(fixture("tune.flac")).unwrap();
        let mut reader = FlacReader::open(file, &AudioLimits::for_memory()).unwrap();
        reader.seeks = vec![SeekPoint {
            sample: 0,
            offset: u64::MAX - 1,
        }];
        assert_eq!(reader.seek_offset(0), reader.audio_start);
    }

    #[test]
    fn thirty_two_wasted_bits_are_refused() {
        // Constant subframe, wasted-bits flag, then 31 zeros and a one.
        let data = [0x01, 0x00, 0x00, 0x00, 0x01, 0x80];
        let mut out = [0i32; 4];
        assert!(decode_subframe(&mut MsbBits::new(&data), &mut out, 33).is_err());
    }

    #[test]
    fn mid_side_keeps_full_scale_samples() {
        let mut planes = vec![vec![i32::MAX - 1], vec![2]];
        undo_channel_coding(&mut planes, 10);
        assert_eq!(planes, [[i32::MAX], [i32::MAX - 2]]);
    }
}
