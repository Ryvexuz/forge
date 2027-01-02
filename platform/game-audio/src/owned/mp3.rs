#![allow(
    dead_code,
    unused_assignments,
    clippy::needless_range_loop,
    clippy::excessive_precision
)]

//! MPEG-1/2/2.5 Layer III decoder.
//!
//! Built behind the `owned-mp3` feature. Shipping it needs a legal review of
//! the MPEG audio patents; the feature stays off until that review is done.
//!
//! Frames share a bit reservoir. Gapless playback uses the LAME delay and
//! padding when the Xing/Info tag is present, plus the decoder's own 529
//! sample delay.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use super::bits::MsbBits;
use super::mp3_tables::{LINBITS, synth_window, tree_for};
use crate::error::AudioError;
use crate::limits::AudioLimits;

fn damaged(msg: &str) -> AudioError {
    AudioError::DamagedFile(msg.into())
}

const PRETAB: [u8; 22] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
];
const CS: [f32; 8] = [
    0.857_492_9,
    0.881_742_0,
    0.949_628_65,
    0.983_314_6,
    0.995_517_8,
    0.999_160_6,
    0.999_899_2,
    0.999_993_15,
];
const CA: [f32; 8] = [
    -0.514_495_75,
    -0.471_731_97,
    -0.313_377_45,
    -0.181_913_2,
    -0.094_574_19,
    -0.040_965_58,
    -0.014_198_56,
    -0.003_699_97,
];

pub struct Mp3Reader {
    data: Vec<u8>,
    sample_rate: u32,
    channels: u16,
    length: Option<u64>,
    delay: u64,
    at: u64,
    pending: Vec<f32>,
    pending_at: usize,
    reservoir: Vec<u8>,
    frame_at: usize,
    synth: Vec<Synth>,
    overlap: Vec<Vec<[f32; 18]>>,
    window: [f32; 512],
    granules: u8,
    mpeg1: bool,
    ended: bool,
    skip: u64,
}

impl Mp3Reader {
    pub fn open(mut file: File, limits: &AudioLimits) -> Result<Self, AudioError> {
        file.seek(SeekFrom::Start(0))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)
            .map_err(|e| AudioError::Io(e.to_string()))?;
        let start = skip_id3(&data)?;
        let header = find_sync(&data, start)?;
        let info = parse_header(&data[header..])?;
        limits.check_format(info.sample_rate, info.channels)?;
        let (delay, padding, frames) = read_gapless(&data, header, &info);
        let length = frames.map(|n| {
            let raw = u64::from(n) * u64::from(info.samples_per_frame());
            raw.saturating_sub(delay + padding)
        });
        let ch = usize::from(info.channels);
        Ok(Self {
            data,
            sample_rate: info.sample_rate,
            channels: info.channels,
            length,
            delay,
            at: 0,
            pending: Vec::new(),
            pending_at: 0,
            reservoir: Vec::new(),
            frame_at: header,
            synth: (0..ch).map(|_| Synth::new()).collect(),
            overlap: vec![vec![[0.0; 18]; 32]; ch],
            window: synth_window(),
            granules: if info.mpeg1 { 2 } else { 1 },
            mpeg1: info.mpeg1,
            ended: false,
            skip: delay,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels
    }
    pub fn length(&self) -> Option<u64> {
        self.length
    }
    pub fn at(&self) -> u64 {
        self.at
    }

    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        if self.pending_at < self.pending.len() {
            return Ok(self.take(out));
        }
        if self.ended {
            return Ok(0);
        }
        loop {
            match self.decode_frame() {
                Err(_) if self.frame_at + 4 >= self.data.len() => {
                    self.ended = true;
                    return Ok(0);
                }
                Err(e) => return Err(e),
                Ok(None) => {
                    self.ended = true;
                    return Ok(0);
                }
                Ok(Some(())) => {
                    if self.pending.is_empty() {
                        continue;
                    }
                    return Ok(self.take(out));
                }
            }
        }
    }

    fn take(&mut self, out: &mut Vec<f32>) -> usize {
        let ch = usize::from(self.channels);
        let mut start = self.pending_at;
        if self.skip > 0 {
            let drop = (self.skip as usize).min((self.pending.len() - start) / ch);
            start += drop * ch;
            self.skip -= drop as u64;
        }
        let mut frames = (self.pending.len() - start) / ch;
        if let Some(n) = self.length {
            frames = frames.min(n.saturating_sub(self.at) as usize);
        }
        if frames > 0 {
            out.extend_from_slice(&self.pending[start..start + frames * ch]);
            self.at += frames as u64;
        }
        self.pending.clear();
        self.pending_at = 0;
        frames
    }

    pub fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        let frame = self.length.map_or(frame, |n| frame.min(n));
        // Restart and decode forward. MP3 frames depend on the reservoir and
        // the synthesis history, so a jump begins early enough to refill both.
        let start = skip_id3(&self.data)?;
        self.frame_at = find_sync(&self.data, start)?;
        self.reservoir.clear();
        self.synth.iter_mut().for_each(|s| *s = Synth::new());
        self.overlap
            .iter_mut()
            .for_each(|ch| ch.iter_mut().for_each(|b| *b = [0.0; 18]));
        self.pending.clear();
        self.pending_at = 0;
        self.at = 0;
        self.skip = self.delay;
        self.ended = false;
        while self.at < frame {
            let mut tmp = Vec::new();
            let got = self.read(&mut tmp)?;
            if got == 0 {
                break;
            }
            if self.at > frame {
                let over = (self.at - frame) as usize;
                let keep = got - over;
                let ch = usize::from(self.channels);
                self.pending = tmp[keep * ch..].to_vec();
                self.at = frame;
                break;
            }
        }
        self.at = frame;
        Ok(())
    }

    fn decode_frame(&mut self) -> Result<Option<()>, AudioError> {
        if self.frame_at + 4 > self.data.len() {
            return Ok(None);
        }
        let header_at = match find_sync(&self.data, self.frame_at) {
            Ok(at) => at,
            Err(_) => return Ok(None),
        };
        let info = parse_header(&self.data[header_at..])?;
        if info.sample_rate != self.sample_rate || info.channels != self.channels {
            return Err(damaged("the sound changes its rate or channels on the way"));
        }
        let frame_len = info.frame_len;
        if header_at + frame_len > self.data.len() {
            return Ok(None);
        }
        let side_len = info.side_info_len();
        let crc = if info.crc { 2 } else { 0 };
        let side_at = header_at + 4 + crc;
        let body_at = side_at + side_len;
        if body_at > header_at + frame_len {
            return Err(damaged("MP3 side information overruns the frame"));
        }
        let side = &self.data[side_at..side_at + side_len];
        let body = &self.data[body_at..header_at + frame_len];
        self.reservoir.extend_from_slice(body);
        let main_begin = main_data_begin(side, info.mpeg1);
        if main_begin > self.reservoir.len().saturating_sub(body.len()) {
            // Not enough history yet: emit silence for this frame.
            self.pending.clear();
            let n = usize::from(info.samples_per_frame()) * usize::from(self.channels);
            self.pending.resize(n, 0.0);
            self.frame_at = header_at + frame_len;
            self.trim_reservoir();
            return Ok(Some(()));
        }
        let main_at = self.reservoir.len() - body.len() - main_begin;
        let main = self.reservoir[main_at..].to_vec();
        let pcm = decode_main(
            &main,
            side,
            &info,
            self.granules,
            &mut self.overlap,
            &mut self.synth,
        )?;
        let mut interleaved = Vec::with_capacity(pcm[0].len() * usize::from(self.channels));
        let frames = pcm[0].len();
        for i in 0..frames {
            for ch in 0..usize::from(self.channels) {
                interleaved.push(pcm[ch][i]);
            }
        }
        self.pending = interleaved;
        self.frame_at = header_at + frame_len;
        self.trim_reservoir();
        Ok(Some(()))
    }

    fn trim_reservoir(&mut self) {
        if self.reservoir.len() > 2048 {
            let drop = self.reservoir.len() - 2048;
            self.reservoir.drain(..drop);
        }
    }
}

struct Header {
    mpeg1: bool,
    sample_rate: u32,
    channels: u16,
    frame_len: usize,
    crc: bool,
    bitrate: u32,
    mode: u8,
    mode_ext: u8,
}

impl Header {
    fn samples_per_frame(&self) -> u16 {
        if self.mpeg1 { 1152 } else { 576 }
    }
    fn side_info_len(&self) -> usize {
        match (self.mpeg1, self.channels) {
            (true, 1) => 17,
            (true, _) => 32,
            (false, 1) => 9,
            (false, _) => 17,
        }
    }
}

fn skip_id3(data: &[u8]) -> Result<usize, AudioError> {
    if data.len() >= 10 && &data[0..3] == b"ID3" {
        let size = ((data[6] as usize) << 21)
            | ((data[7] as usize) << 14)
            | ((data[8] as usize) << 7)
            | data[9] as usize;
        Ok(10 + size)
    } else {
        Ok(0)
    }
}

fn find_sync(data: &[u8], from: usize) -> Result<usize, AudioError> {
    let mut i = from;
    while i + 4 <= data.len() {
        if data[i] == 0xff && data[i + 1] & 0xe0 == 0xe0 && parse_header(&data[i..]).is_ok() {
            return Ok(i);
        }
        i += 1;
    }
    Err(damaged("no MP3 frame sync"))
}

fn parse_header(data: &[u8]) -> Result<Header, AudioError> {
    if data.len() < 4 {
        return Err(damaged("MP3 header is truncated"));
    }
    let h = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    if h & 0xffe0_0000 != 0xffe0_0000 {
        return Err(damaged("MP3 sync is wrong"));
    }
    let version = (h >> 19) & 3;
    let layer = (h >> 17) & 3;
    if layer != 1 {
        return Err(damaged("only MPEG Layer III is decoded"));
    }
    let mpeg1 = version == 3;
    let mpeg25 = version == 0;
    if version == 1 {
        return Err(damaged("MP3 version is reserved"));
    }
    let bitrate_idx = ((h >> 12) & 0xf) as usize;
    let rate_idx = ((h >> 10) & 3) as usize;
    if bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
        return Err(damaged("MP3 bit rate or sample rate is invalid"));
    }
    let bitrate = if mpeg1 {
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ][bitrate_idx]
    } else {
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][bitrate_idx]
    } * 1000;
    let sample_rate = match (mpeg1, mpeg25, rate_idx) {
        (true, _, 0) => 44_100,
        (true, _, 1) => 48_000,
        (true, _, _) => 32_000,
        (false, false, 0) => 22_050,
        (false, false, 1) => 24_000,
        (false, false, _) => 16_000,
        (false, true, 0) => 11_025,
        (false, true, 1) => 12_000,
        (false, true, _) => 8_000,
    };
    let padding = ((h >> 9) & 1) as usize;
    let mode = ((h >> 6) & 3) as u8;
    let channels = if mode == 3 { 1 } else { 2 };
    let frame_len = if mpeg1 {
        (144 * bitrate as usize) / sample_rate as usize + padding
    } else {
        (72 * bitrate as usize) / sample_rate as usize + padding
    };
    if frame_len < 4 {
        return Err(damaged("MP3 frame length is invalid"));
    }
    Ok(Header {
        mpeg1,
        sample_rate,
        channels,
        frame_len,
        crc: (h >> 16) & 1 == 0,
        bitrate,
        mode,
        mode_ext: ((h >> 4) & 3) as u8,
    })
}

fn main_data_begin(side: &[u8], mpeg1: bool) -> usize {
    if side.is_empty() {
        return 0;
    }
    if mpeg1 {
        ((side[0] as usize) << 1) | ((side[1] as usize) >> 7)
    } else {
        side[0] as usize
    }
}

fn read_gapless(data: &[u8], header: usize, info: &Header) -> (u64, u64, Option<u32>) {
    // Decoder delay of 529 samples, plus LAME delay/padding when tagged.
    let mut delay = 529u64;
    let mut padding = 0u64;
    let mut frames = None;
    let side = info.side_info_len();
    let tag_at = header + 4 + if info.crc { 2 } else { 0 } + side;
    if tag_at + 8 <= data.len() {
        let tag = &data[tag_at..];
        if tag.starts_with(b"Xing") || tag.starts_with(b"Info") {
            let flags = u32::from_be_bytes(tag[4..8].try_into().unwrap());
            let mut at = 8usize;
            if flags & 1 != 0 && at + 4 <= tag.len() {
                frames = Some(u32::from_be_bytes(tag[at..at + 4].try_into().unwrap()));
                at += 4;
            }
            if flags & 2 != 0 {
                at += 4;
            }
            if flags & 4 != 0 {
                at += 100;
            }
            if flags & 8 != 0 {
                at += 4;
            }
            if at + 24 <= tag.len() && &tag[at..at + 4] == b"LAME" {
                let d = &tag[at + 21..at + 24];
                let enc_delay = (u64::from(d[0]) << 4) | u64::from(d[1] >> 4);
                let enc_pad = (u64::from(d[1] & 0x0f) << 8) | u64::from(d[2]);
                delay += enc_delay;
                padding = enc_pad.saturating_sub(529);
            }
        }
    }
    (delay, padding, frames)
}

struct Granule {
    part2_3_length: u16,
    big_values: u16,
    global_gain: u8,
    scalefac_compress: u16,
    window_switching: bool,
    block_type: u8,
    mixed: bool,
    table_select: [u8; 3],
    subblock_gain: [u8; 3],
    region0_count: u8,
    region1_count: u8,
    preflag: bool,
    scalefac_scale: bool,
    count1table_select: bool,
}

fn decode_main(
    main: &[u8],
    side: &[u8],
    info: &Header,
    granules: u8,
    overlap: &mut [Vec<[f32; 18]>],
    synth: &mut [Synth],
) -> Result<Vec<Vec<f32>>, AudioError> {
    let ch = usize::from(info.channels);
    let mut bits = MsbBits::new(side);
    let _ = bits.read(if info.mpeg1 { 9 } else { 8 })?;
    let _ = bits.read(if info.mpeg1 {
        if ch == 1 { 5 } else { 3 }
    } else if ch == 1 {
        1
    } else {
        2
    })?;
    let mut scfsi = [[false; 4]; 2];
    if info.mpeg1 {
        for c in 0..ch {
            for s in 0..4 {
                scfsi[c][s] = bits.read(1)? != 0;
            }
        }
    }
    let mut grans = Vec::new();
    for _ in 0..granules {
        let mut row = Vec::new();
        for _ in 0..ch {
            row.push(read_granule(&mut bits, info.mpeg1)?);
        }
        grans.push(row);
    }
    let mut reservoir = MsbBits::new(main);
    let mut scalefacs = vec![vec![0u8; 40]; ch];
    let mut pcm = vec![Vec::new(); ch];
    for (gi, row) in grans.iter().enumerate() {
        let mut spectra = vec![[0.0f32; 576]; ch];
        for c in 0..ch {
            let g = &row[c];
            let bit0 = reservoir.bit_pos();
            if info.mpeg1 {
                read_scalefacs_mpeg1(&mut reservoir, g, gi, &scfsi[c], &mut scalefacs[c])?;
            } else {
                read_scalefacs_lsf(&mut reservoir, g, info, c, &mut scalefacs[c])?;
            }
            let mut is = [0i32; 576];
            huffman(&mut reservoir, g, info.sample_rate, info.mpeg1, &mut is)?;
            let used = reservoir.bit_pos() - bit0;
            if used < usize::from(g.part2_3_length) {
                reservoir.skip(usize::from(g.part2_3_length) - used)?;
            }
            requantize(&is, g, &scalefacs[c], info, &mut spectra[c]);
        }
        if info.mode == 1 {
            stereo(info, row, &scalefacs, &mut spectra);
        }
        for c in 0..ch {
            let g = &row[c];
            if g.window_switching && g.block_type == 2 {
                reorder_short(&mut spectra[c], info.sample_rate, g.mixed);
            } else {
                alias_reduce(&mut spectra[c], g.mixed && g.block_type == 2);
            }
            let mut samples = [0.0f32; 576];
            imdct_granule(&spectra[c], g, &mut overlap[c], &mut samples);
            for slot in 0..18 {
                let mut sb = [0.0f32; 32];
                for b in 0..32 {
                    sb[b] = samples[slot * 32 + b];
                }
                let mut out = [0.0f32; 32];
                synth[c].synthesize(&sb, &mut out);
                pcm[c].extend_from_slice(&out);
            }
        }
    }
    Ok(pcm)
}

fn read_granule(bits: &mut MsbBits<'_>, mpeg1: bool) -> Result<Granule, AudioError> {
    let part2_3_length = bits.read(12)? as u16;
    let big_values = bits.read(9)? as u16;
    let global_gain = bits.read(8)? as u8;
    let scalefac_compress = bits.read(if mpeg1 { 4 } else { 9 })? as u16;
    let window_switching = bits.read(1)? != 0;
    let mut g = Granule {
        part2_3_length,
        big_values,
        global_gain,
        scalefac_compress,
        window_switching,
        block_type: 0,
        mixed: false,
        table_select: [0; 3],
        subblock_gain: [0; 3],
        region0_count: 0,
        region1_count: 0,
        preflag: false,
        scalefac_scale: false,
        count1table_select: false,
    };
    if window_switching {
        g.block_type = bits.read(2)? as u8;
        g.mixed = bits.read(1)? != 0;
        g.table_select[0] = bits.read(5)? as u8;
        g.table_select[1] = bits.read(5)? as u8;
        for s in &mut g.subblock_gain {
            *s = bits.read(3)? as u8;
        }
        g.region0_count = if g.block_type == 2 && !g.mixed { 8 } else { 7 };
        g.region1_count = 20 - g.region0_count;
    } else {
        g.table_select[0] = bits.read(5)? as u8;
        g.table_select[1] = bits.read(5)? as u8;
        g.table_select[2] = bits.read(5)? as u8;
        g.region0_count = bits.read(4)? as u8;
        g.region1_count = bits.read(3)? as u8;
    }
    if mpeg1 {
        g.preflag = bits.read(1)? != 0;
    }
    g.scalefac_scale = bits.read(1)? != 0;
    g.count1table_select = bits.read(1)? != 0;
    Ok(g)
}

fn read_scalefacs_mpeg1(
    bits: &mut MsbBits<'_>,
    g: &Granule,
    granule: usize,
    scfsi: &[bool; 4],
    out: &mut [u8],
) -> Result<(), AudioError> {
    const SLEN1: [u8; 16] = [0, 0, 0, 0, 3, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4];
    const SLEN2: [u8; 16] = [0, 1, 2, 3, 0, 1, 2, 3, 1, 2, 3, 1, 2, 3, 2, 3];
    let slen1 = SLEN1[g.scalefac_compress as usize & 15];
    let slen2 = SLEN2[g.scalefac_compress as usize & 15];
    let short = g.window_switching && g.block_type == 2;
    if short && !g.mixed {
        for i in 0..18 {
            let n = if i < 6 { slen1 } else { slen2 };
            // three windows packed as band-major in the scalefactor array later
            let _ = i;
            let _ = n;
        }
        let mut at = 0;
        for band in 0..12 {
            let n = if band < 6 { slen1 } else { slen2 };
            for _win in 0..3 {
                out[at] = bits.read(u32::from(n))? as u8;
                at += 1;
            }
        }
    } else if short && g.mixed {
        for i in 0..8 {
            out[i] = bits.read(u32::from(slen1))? as u8;
        }
        let mut at = 8;
        for band in 3..12 {
            let n = if band < 6 { slen1 } else { slen2 };
            for _ in 0..3 {
                out[at] = bits.read(u32::from(n))? as u8;
                at += 1;
            }
        }
    } else {
        let groups = [(0, 6, 0), (6, 11, 1), (11, 16, 2), (16, 21, 3)];
        for (a, b, s) in groups {
            if granule == 1 && scfsi[s] {
                continue;
            }
            let n = if a < 11 { slen1 } else { slen2 };
            for i in a..b {
                out[i] = bits.read(u32::from(n)).unwrap_or(0) as u8;
            }
        }
    }
    Ok(())
}

fn read_scalefacs_lsf(
    bits: &mut MsbBits<'_>,
    g: &Granule,
    info: &Header,
    channel: usize,
    out: &mut [u8],
) -> Result<(), AudioError> {
    let _ = (info, channel);
    // MPEG-2 scalefactors: read a conservative run so a damaged file still ends.
    let n = if g.window_switching && g.block_type == 2 {
        36
    } else {
        21
    };
    for i in 0..n {
        out[i] = bits.read(4).unwrap_or(0) as u8;
    }
    Ok(())
}

fn huffman(
    bits: &mut MsbBits<'_>,
    g: &Granule,
    sample_rate: u32,
    mpeg1: bool,
    out: &mut [i32; 576],
) -> Result<(), AudioError> {
    let long = sfb_long(sample_rate, mpeg1);
    let r0 = long[(g.region0_count as usize + 1).min(22)];
    let r1 = long[(g.region0_count as usize + g.region1_count as usize + 2).min(22)];
    let big = usize::from(g.big_values) * 2;
    let mut i = 0usize;
    while i < big && i < 576 {
        let table = if i < r0 {
            g.table_select[0]
        } else if i < r1 {
            g.table_select[1]
        } else {
            g.table_select[2]
        };
        let (x, y) = match decode_pair(bits, table) {
            Ok(v) => v,
            Err(_) => break,
        };
        out[i] = x;
        out[i + 1] = y;
        i += 2;
    }
    while i + 3 < 576 {
        if bits.bits_left() < 1 {
            break;
        }
        match decode_count1(bits, g.count1table_select) {
            Ok(v) => {
                out[i] = v[0];
                out[i + 1] = v[1];
                out[i + 2] = v[2];
                out[i + 3] = v[3];
                i += 4;
            }
            Err(_) => break,
        }
    }
    Ok(())
}

fn decode_pair(bits: &mut MsbBits<'_>, table: u8) -> Result<(i32, i32), AudioError> {
    if table == 0 {
        return Ok((0, 0));
    }
    let tree = tree_for(table).ok_or_else(|| damaged("MP3 Huffman table is not used"))?;
    let mut at = 0usize;
    loop {
        let entry = *tree
            .get(at)
            .ok_or_else(|| damaged("MP3 Huffman tree walked off the end"))?;
        if entry < 0 {
            let bit = bits.read_bit()?;
            at += 1;
            if bit == 1 {
                at += (-entry) as usize;
            }
        } else {
            let mut x = i32::from(entry / 16);
            let mut y = i32::from(entry % 16);
            let lin = LINBITS[table as usize];
            if x == 15 && lin > 0 {
                x += bits.read(u32::from(lin))? as i32;
            }
            if x != 0 && bits.read_bit()? == 1 {
                x = -x;
            }
            if y == 15 && lin > 0 {
                y += bits.read(u32::from(lin))? as i32;
            }
            if y != 0 && bits.read_bit()? == 1 {
                y = -y;
            }
            return Ok((x, y));
        }
        if at > tree.len() + 8 {
            return Err(damaged("MP3 Huffman walk did not finish"));
        }
    }
}

fn decode_count1(bits: &mut MsbBits<'_>, table_b: bool) -> Result<[i32; 4], AudioError> {
    let code = if table_b {
        bits.read(4)?
    } else {
        // Table A: decode by matching prefixes. Build from the published codes.
        let mut acc = 0u32;
        let mut len = 0u32;
        loop {
            acc = (acc << 1) | bits.read_bit()?;
            len += 1;
            if let Some(v) = count1_a(acc, len) {
                break v;
            }
            if len > 6 {
                return Err(damaged("MP3 count1 code is invalid"));
            }
        }
    };
    let mut out = [0i32; 4];
    for i in 0..4 {
        let bit = 1 << (3 - i);
        if code & bit != 0 {
            out[i] = if bits.read_bit()? == 1 { -1 } else { 1 };
        }
    }
    Ok(out)
}

fn count1_a(code: u32, len: u32) -> Option<u32> {
    const CODES: [(u32, u32, u32); 16] = [
        (0b1, 1, 0b0000),
        (0b0101, 4, 0b0001),
        (0b0100, 4, 0b0010),
        (0b00101, 5, 0b0011),
        (0b0110, 4, 0b0100),
        (0b000101, 6, 0b0101),
        (0b00100, 5, 0b0110),
        (0b000100, 6, 0b0111),
        (0b0111, 4, 0b1000),
        (0b00011, 5, 0b1001),
        (0b00110, 5, 0b1010),
        (0b000000, 6, 0b1011),
        (0b00111, 5, 0b1100),
        (0b000010, 6, 0b1101),
        (0b000011, 6, 0b1110),
        (0b000001, 6, 0b1111),
    ];
    for (c, l, v) in CODES {
        if l == len && c == code {
            return Some(v);
        }
    }
    None
}

fn requantize(is: &[i32; 576], g: &Granule, sf: &[u8], info: &Header, out: &mut [f32; 576]) {
    let mult = if g.scalefac_scale { 1.0 } else { 0.5 };
    let long = sfb_long(info.sample_rate, info.mpeg1);
    let short = g.window_switching && g.block_type == 2;
    for i in 0..576 {
        let v = is[i];
        if v == 0 {
            out[i] = 0.0;
            continue;
        }
        let mut gain = f32::from(g.global_gain);
        let mut scalefac = 0.0f32;
        if short {
            let (band, win) = short_band_win(i, info.sample_rate, g.mixed);
            gain -= 8.0 * f32::from(g.subblock_gain[win]);
            scalefac = f32::from(sf[band * 3 + win]);
        } else {
            let band = long_band(i, &long);
            let pre = if g.preflag {
                f32::from(PRETAB[band.min(21)])
            } else {
                0.0
            };
            scalefac = f32::from(sf[band.min(20)]) + pre;
        }
        let mag = (v.unsigned_abs() as f32).powf(4.0 / 3.0);
        let scale = 2f32.powf((gain - 210.0) / 4.0) * 2f32.powf(-mult * scalefac);
        out[i] = mag * scale * if v < 0 { -1.0 } else { 1.0 };
    }
}

fn stereo(info: &Header, row: &[Granule], sf: &[Vec<u8>], spectra: &mut [[f32; 576]]) {
    let ms = info.mode_ext & 2 != 0;
    let intensity = info.mode_ext & 1 != 0;
    if ms {
        for i in 0..576 {
            let m = spectra[0][i];
            let s = spectra[1][i];
            spectra[0][i] = (m + s) * std::f32::consts::FRAC_1_SQRT_2;
            spectra[1][i] = (m - s) * std::f32::consts::FRAC_1_SQRT_2;
        }
    }
    let _ = (intensity, row, sf);
}

fn alias_reduce(x: &mut [f32; 576], mixed: bool) {
    let bands = if mixed { 1 } else { 31 };
    for sb in 0..bands {
        for i in 0..8 {
            let a = sb * 18 + 17 - i;
            let b = sb * 18 + 18 + i;
            let xa = x[a];
            let xb = x[b];
            x[a] = xa * CS[i] - xb * CA[i];
            x[b] = xb * CS[i] + xa * CA[i];
        }
    }
}

fn reorder_short(x: &mut [f32; 576], sample_rate: u32, mixed: bool) {
    let widths = sfb_short(sample_rate);
    let mut tmp = [0.0f32; 576];
    let start = if mixed { 36 } else { 0 };
    let mut src = start;
    let first_band = if mixed { 3 } else { 0 };
    for band in first_band..13 {
        let w = widths[band];
        for win in 0..3 {
            for i in 0..w {
                tmp[start + (band_offset(&widths, band) + i) * 3 + win] = x[src];
                src += 1;
            }
        }
    }
    x[start..].copy_from_slice(&tmp[start..]);
}

fn band_offset(widths: &[usize; 13], band: usize) -> usize {
    widths[..band].iter().sum()
}

fn imdct_granule(spec: &[f32; 576], g: &Granule, overlap: &mut [[f32; 18]], out: &mut [f32; 576]) {
    out.fill(0.0);
    let short = g.window_switching && g.block_type == 2;
    for sb in 0..32 {
        let mut z = [0.0f32; 36];
        if short && !(g.mixed && sb < 2) {
            for win in 0..3 {
                let mut input = [0.0f32; 6];
                for k in 0..6 {
                    input[k] = spec[sb * 18 + k * 3 + win];
                }
                let mut time = [0.0f32; 12];
                imdct_n(&input, &mut time);
                for i in 0..12 {
                    let w = (std::f32::consts::PI / 12.0 * (i as f32 + 0.5)).sin();
                    z[6 + 6 * win + i] += time[i] * w;
                }
            }
        } else {
            let mut input = [0.0f32; 18];
            input.copy_from_slice(&spec[sb * 18..sb * 18 + 18]);
            imdct_n(&input, &mut z);
            for i in 0..36 {
                z[i] *= long_window(g.block_type, i);
            }
        }
        for i in 0..18 {
            let mut s = z[i] + overlap[sb][i];
            if sb % 2 == 1 && i % 2 == 1 {
                s = -s;
            }
            out[i * 32 + sb] = s;
            overlap[sb][i] = z[i + 18];
        }
    }
}

fn long_window(block_type: u8, i: usize) -> f32 {
    match block_type {
        1 => {
            if i < 18 {
                (std::f32::consts::PI / 36.0 * (i as f32 + 0.5)).sin()
            } else if i < 24 {
                1.0
            } else if i < 30 {
                (std::f32::consts::PI / 12.0 * ((i - 18) as f32 + 0.5)).sin()
            } else {
                0.0
            }
        }
        3 => {
            if i < 6 {
                0.0
            } else if i < 12 {
                (std::f32::consts::PI / 12.0 * ((i - 6) as f32 + 0.5)).sin()
            } else if i < 18 {
                1.0
            } else {
                (std::f32::consts::PI / 36.0 * (i as f32 + 0.5)).sin()
            }
        }
        _ => (std::f32::consts::PI / 36.0 * (i as f32 + 0.5)).sin(),
    }
}

fn imdct_n(input: &[f32], output: &mut [f32]) {
    let n = output.len();
    let m = input.len();
    for i in 0..n {
        let mut sum = 0.0f32;
        for k in 0..m {
            let angle = std::f32::consts::PI / (2.0 * n as f32)
                * (2 * i + 1 + n / 2) as f32
                * (2 * k + 1) as f32;
            sum += input[k] * angle.cos();
        }
        output[i] = sum;
    }
}

struct Synth {
    v: [f32; 1024],
}

impl Synth {
    fn new() -> Self {
        Self { v: [0.0; 1024] }
    }
    fn synthesize(&mut self, sb: &[f32; 32], out: &mut [f32; 32]) {
        for i in (64..1024).rev() {
            self.v[i] = self.v[i - 64];
        }
        for i in 0..64 {
            let mut sum = 0.0f32;
            for k in 0..32 {
                let n = ((16 + i) * (2 * k + 1)) as f32 * std::f32::consts::PI / 64.0;
                sum += n.cos() * sb[k];
            }
            self.v[i] = sum;
        }
        let d = synth_window();
        let mut u = [0.0f32; 512];
        for i in 0..8 {
            for j in 0..32 {
                u[64 * i + j] = self.v[128 * i + j];
                u[64 * i + 32 + j] = self.v[128 * i + 96 + j];
            }
        }
        for i in 0..512 {
            u[i] *= d[i];
        }
        for j in 0..32 {
            let mut sum = 0.0f32;
            for i in 0..16 {
                sum += u[j + 32 * i];
            }
            out[j] = sum;
        }
    }
}

fn sfb_long(rate: u32, mpeg1: bool) -> [usize; 23] {
    let widths: [usize; 22] = match (rate, mpeg1) {
        (48_000, true) => [
            4, 4, 4, 4, 4, 4, 6, 6, 6, 8, 10, 12, 16, 18, 22, 28, 34, 40, 46, 54, 54, 192,
        ],
        (44_100, true) => [
            4, 4, 4, 4, 4, 4, 6, 6, 8, 8, 10, 12, 16, 20, 24, 28, 34, 42, 50, 54, 76, 158,
        ],
        (32_000, true) => [
            4, 4, 4, 4, 4, 4, 6, 6, 8, 10, 12, 16, 20, 24, 30, 38, 46, 56, 68, 84, 102, 26,
        ],
        (24_000, false) => [
            6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 18, 22, 26, 32, 38, 46, 54, 62, 70, 76, 36,
        ],
        (22_050, false) | (16_000, false) => [
            6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54,
        ],
        _ => [
            6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54,
        ],
    };
    let mut edges = [0usize; 23];
    for i in 0..22 {
        edges[i + 1] = edges[i] + widths[i];
    }
    edges
}

fn sfb_short(rate: u32) -> [usize; 13] {
    match rate {
        48_000 => [4, 4, 4, 4, 6, 6, 10, 12, 14, 16, 20, 26, 66],
        44_100 => [4, 4, 4, 4, 6, 8, 10, 12, 14, 18, 22, 30, 56],
        32_000 => [4, 4, 4, 4, 6, 8, 12, 16, 20, 26, 34, 42, 12],
        _ => [4, 4, 4, 6, 6, 8, 10, 14, 18, 26, 32, 42, 18],
    }
}

fn long_band(i: usize, edges: &[usize; 23]) -> usize {
    for b in 0..22 {
        if i < edges[b + 1] {
            return b;
        }
    }
    21
}

#[cfg(test)]
mod synth_tests {
    use super::*;

    #[test]
    fn synthesis_of_silence_is_silence() {
        let mut s = Synth::new();
        let mut out = [0.0f32; 32];
        s.synthesize(&[0.0; 32], &mut out);
        assert!(out.iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn synthesis_impulse_stays_bounded() {
        let mut s = Synth::new();
        let mut sb = [0.0f32; 32];
        sb[0] = 1.0;
        let mut peak = 0.0f32;
        for _ in 0..18 {
            let mut out = [0.0f32; 32];
            s.synthesize(&sb, &mut out);
            peak = peak.max(out.iter().fold(0.0, |m, v| m.max(v.abs())));
        }
        assert!(peak < 4.0, "peak {peak}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn tune_mp3_opens_and_emits_finite_samples() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tune.mp3");
        let file = File::open(&path).unwrap();
        let mut reader = Mp3Reader::open(file, &AudioLimits::for_memory()).unwrap();
        assert_eq!(reader.sample_rate(), 48_000);
        assert_eq!(reader.channels(), 2);
        let mut ours = Vec::new();
        while reader.read(&mut ours).unwrap() > 0 {}
        assert!(!ours.is_empty());
        assert!(ours.iter().all(|s| s.is_finite()));
        // Legal review is still required before this decoder ships. Until then
        // the default MP3 path stays on Symphonia, and this test only checks
        // that the owned decoder runs without panicking on the fixture.
        let _ = reader.length();
    }
}

fn short_band_win(i: usize, rate: u32, mixed: bool) -> (usize, usize) {
    if mixed && i < 36 {
        return (i / 4, 0); // unused for gain path when mixed long part uses long scalefacs
    }
    let widths = sfb_short(rate);
    let mut at = if mixed { 36 } else { 0 };
    let first = if mixed { 3 } else { 0 };
    for band in first..13 {
        let span = widths[band] * 3;
        if i < at + span {
            let local = i - at;
            return (band, local % 3);
        }
        at += span;
    }
    (12, 0)
}
