#![allow(clippy::needless_range_loop)]

//! Vorbis I decoder, from the public specification.
//!
//! Headers set up codebooks, floors, residues, mappings and modes. Audio
//! packets rebuild a spectrum, invert the MDCT, and overlap-add. Channel
//! order is remapped to the WAV speaker order the rest of the engine uses.

use super::bits::{LsbBits, ilog};
use super::mdct::imdct;
use super::ogg::{OggReader, Packet};
use super::vorbis_tables::FLOOR1_INVERSE_DB;
use crate::error::AudioError;
use crate::limits::AudioLimits;
use std::fs::File;

fn damaged(msg: &str) -> AudioError {
    AudioError::DamagedFile(msg.into())
}

fn unsupported(msg: &str) -> AudioError {
    AudioError::UnsupportedFormat(msg.into())
}

/// WAV speaker `i` is Vorbis/Opus channel `SPEAKERS[channels-1][i]`.
const SPEAKERS: [&[usize]; 8] = [
    &[0],
    &[0, 1],
    &[0, 2, 1],
    &[0, 1, 2, 3],
    &[0, 2, 1, 3, 4],
    &[0, 2, 1, 5, 3, 4],
    &[0, 2, 1, 6, 5, 3, 4],
    &[0, 2, 1, 7, 5, 6, 3, 4],
];

/// Most codebook entries, summed over every codebook, and most lookup values
/// in one codebook. Encoders in use stay far below this.
const MAX_CODEBOOK_VALUES: usize = 1 << 21;

struct HuffNode {
    child: [Option<usize>; 2],
    entry: Option<u32>,
}

struct Codebook {
    dimensions: usize,
    tree: Vec<HuffNode>,
    single: Option<u32>,
    lookup_type: u8,
    min_value: f32,
    delta_value: f32,
    sequence_p: bool,
    lookup_values: usize,
    multiplicands: Vec<u32>,
}

impl Codebook {
    fn decode_scalar(&self, bits: &mut LsbBits<'_>) -> Result<u32, AudioError> {
        if let Some(entry) = self.single {
            let _ = bits.read_bit();
            return Ok(entry);
        }
        let mut node = 0usize;
        for _ in 0..32 {
            let bit = bits.read_bit()? as usize;
            let next = self.tree[node].child[bit]
                .ok_or_else(|| damaged("a Vorbis codeword is not in its codebook"))?;
            node = next;
            if let Some(entry) = self.tree[node].entry {
                return Ok(entry);
            }
        }
        Err(damaged("a Vorbis codeword is not in its codebook"))
    }

    fn decode_vq(&self, bits: &mut LsbBits<'_>, out: &mut [f32]) -> Result<(), AudioError> {
        if self.lookup_type == 0 {
            return Err(damaged("a Vorbis codebook has no vector lookup"));
        }
        let entry = self.decode_scalar(bits)? as usize;
        self.unpack_vector(entry, out)
    }

    fn unpack_vector(&self, entry: usize, out: &mut [f32]) -> Result<(), AudioError> {
        if out.len() < self.dimensions {
            return Err(damaged("Vorbis vector is shorter than the codebook"));
        }
        let mut last = 0.0f32;
        if self.lookup_type == 1 {
            let mut divisor = 1usize;
            for i in 0..self.dimensions {
                let off = (entry / divisor) % self.lookup_values.max(1);
                let v = self.multiplicands.get(off).copied().unwrap_or(0) as f32 * self.delta_value
                    + self.min_value
                    + last;
                out[i] = v;
                if self.sequence_p {
                    last = v;
                }
                divisor = divisor.saturating_mul(self.lookup_values.max(1));
            }
        } else {
            for (i, slot) in out.iter_mut().take(self.dimensions).enumerate() {
                let off = entry * self.dimensions + i;
                let v = self.multiplicands.get(off).copied().unwrap_or(0) as f32 * self.delta_value
                    + self.min_value
                    + last;
                *slot = v;
                if self.sequence_p {
                    last = v;
                }
            }
        }
        Ok(())
    }
}

enum Floor {
    /// Floor 0 is parsed so a file that uses it is refused cleanly.
    Zero,
    One(Floor1),
}

struct Floor1 {
    partitions: usize,
    partition_class: Vec<usize>,
    class_dim: Vec<usize>,
    class_subs: Vec<u32>,
    class_master: Vec<usize>,
    subclass_books: Vec<Vec<i32>>,
    multiplier: u32,
    x_list: Vec<u16>,
}

struct Residue {
    kind: u16,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: usize,
    classbook: usize,
    books: Vec<[i16; 8]>,
}

struct Mapping {
    submaps: usize,
    mux: Vec<usize>,
    submap_floor: Vec<usize>,
    submap_residue: Vec<usize>,
    coupling: Vec<(usize, usize)>,
}

struct Mode {
    block_flag: bool,
    mapping: usize,
}

struct Setup {
    channels: usize,
    sample_rate: u32,
    bs0: usize,
    bs1: usize,
    books: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
}

pub struct VorbisReader {
    ogg: OggReader,
    setup: Setup,
    at: u64,
    length: Option<u64>,
    prev: Vec<Vec<f32>>,
    prev_block: Option<bool>,
    pending: Vec<f32>,
    pending_at: usize,
    ended: bool,
    primed: bool,
    lead: u64,
    /// After a mid-stream seek, wait for the first page granule and lock `at` to it.
    align_granule: bool,
}

impl VorbisReader {
    pub fn open(file: File, limits: &AudioLimits) -> Result<Self, AudioError> {
        let mut ogg = OggReader::open(file)?;
        let ident = ogg
            .next_packet()?
            .ok_or_else(|| damaged("Vorbis identification header is missing"))?;
        let (channels, sample_rate, bs0, bs1) = parse_ident(&ident.data)?;
        limits.check_format(sample_rate, channels as u16)?;
        let _comment = ogg
            .next_packet()?
            .ok_or_else(|| damaged("Vorbis comment header is missing"))?;
        let setup_pkt = ogg
            .next_packet()?
            .ok_or_else(|| damaged("Vorbis setup header is missing"))?;
        let setup = parse_setup(&setup_pkt.data, channels, sample_rate, bs0, bs1)?;
        let mut reader = Self {
            ogg,
            setup,
            at: 0,
            length: None,
            prev: vec![Vec::new(); channels],
            prev_block: None,
            pending: Vec::new(),
            pending_at: 0,
            ended: false,
            primed: false,
            lead: 4096,
            align_granule: false,
        };
        reader.scan_length()?;
        Ok(reader)
    }

    fn scan_length(&mut self) -> Result<(), AudioError> {
        // Walk packets to the end to learn the last granule, then rewind.
        loop {
            if self.ogg.next_packet()?.is_none() {
                break;
            }
        }
        self.length = self.ogg.last_granule();
        self.ogg.rewind()?;
        // Re-read headers.
        let _ = self.ogg.next_packet()?;
        let _ = self.ogg.next_packet()?;
        let _ = self.ogg.next_packet()?;
        Ok(())
    }

    pub fn sample_rate(&self) -> u32 {
        self.setup.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.setup.channels as u16
    }

    pub fn length(&self) -> Option<u64> {
        self.length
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
        loop {
            let Some(packet) = self.ogg.next_packet()? else {
                self.ended = true;
                return Ok(0);
            };
            if packet.data.is_empty() {
                continue;
            }
            if packet.data[0] & 1 != 0 {
                continue;
            }
            let frames = self.decode_audio(&packet)?;
            if frames == 0 {
                if self.align_granule
                    && let Some(g) = packet.granule
                {
                    self.at = g;
                    self.align_granule = false;
                }
                continue;
            }
            if self.align_granule
                && let Some(g) = packet.granule
            {
                self.at = g.saturating_sub(frames as u64);
                self.align_granule = false;
            }
            self.pending_at = 0;
            return Ok(self.take_pending(out));
        }
    }

    fn take_pending(&mut self, out: &mut Vec<f32>) -> usize {
        let ch = self.setup.channels;
        let start = self.pending_at;
        let mut frames = (self.pending.len() - start) / ch;
        if let Some(n) = self.length {
            frames = frames.min(n.saturating_sub(self.at) as usize);
        }
        out.extend_from_slice(&self.pending[start..start + frames * ch]);
        self.pending.clear();
        self.pending_at = 0;
        self.at += frames as u64;
        frames
    }

    pub fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        let frame = self.length.map_or(frame, |n| frame.min(n));
        self.pending.clear();
        self.pending_at = 0;
        self.prev.iter_mut().for_each(Vec::clear);
        self.prev_block = None;
        self.primed = false;
        self.align_granule = false;
        self.ended = self.length == Some(frame);
        if self.ended {
            self.at = frame;
            return Ok(());
        }
        let target = frame.saturating_sub(self.lead);
        if target == 0 {
            self.ogg.rewind()?;
            let _ = self.ogg.next_packet()?;
            let _ = self.ogg.next_packet()?;
            let _ = self.ogg.next_packet()?;
            self.at = 0;
        } else {
            let start = self.ogg.seek_granule(target)?;
            // After a mid-stream seek the next packets are audio. The first
            // page granule locks the sample count; overlap rebuilds before then.
            self.at = start;
            self.align_granule = true;
        }
        // Decode until we reach `frame`.
        let ch = self.setup.channels;
        while self.at < frame {
            let mut tmp = Vec::new();
            let got = self.read(&mut tmp)?;
            if got == 0 {
                break;
            }
            if self.at > frame {
                let over = (self.at - frame) as usize;
                let keep = got - over;
                self.pending = tmp[keep * ch..].to_vec();
                self.pending_at = 0;
                self.at = frame;
                break;
            }
        }
        self.at = frame;
        Ok(())
    }

    fn decode_audio(&mut self, packet: &Packet) -> Result<usize, AudioError> {
        let mut bits = LsbBits::new(&packet.data);
        if bits.read(1)? != 0 {
            return Ok(0);
        }
        let mode_bits = ilog(self.setup.modes.len() as i32 - 1);
        let mode_number = bits.read(mode_bits)? as usize;
        let mode = self
            .setup
            .modes
            .get(mode_number)
            .ok_or_else(|| damaged("Vorbis mode number is out of range"))?;
        let n = if mode.block_flag {
            self.setup.bs1
        } else {
            self.setup.bs0
        };
        let mut prev_flag = true;
        let mut next_flag = true;
        if mode.block_flag {
            prev_flag = bits.read(1)? != 0;
            next_flag = bits.read(1)? != 0;
        }
        let mapping = self
            .setup
            .mappings
            .get(mode.mapping)
            .ok_or_else(|| damaged("Vorbis mapping number is out of range"))?;
        let ch = self.setup.channels;
        let half = n / 2;
        let mut floors: Vec<Option<FloorState>> = (0..ch).map(|_| None).collect();
        let mut no_residue = vec![false; ch];
        for i in 0..ch {
            let sub = mapping.mux[i];
            let floor_no = mapping.submap_floor[sub];
            match &self.setup.floors[floor_no] {
                Floor::One(f) => match decode_floor1(f, &self.setup.books, &mut bits, half)? {
                    None => no_residue[i] = true,
                    Some(state) => floors[i] = Some(FloorState::One(state)),
                },
                Floor::Zero => {
                    return Err(unsupported("Vorbis floor 0 is not used by these files"));
                }
            }
        }
        if bits.eop {
            // Floor decode hit end of packet: emit silence for this window.
            return self.synth_silence(n, mode.block_flag, prev_flag, next_flag);
        }
        for &(mag, ang) in &mapping.coupling {
            if !no_residue[mag] || !no_residue[ang] {
                no_residue[mag] = false;
                no_residue[ang] = false;
            }
        }
        let mut residue = vec![vec![0.0f32; half]; ch];
        for sub in 0..mapping.submaps {
            let mut bundle = Vec::new();
            let mut flags = Vec::new();
            for j in 0..ch {
                if mapping.mux[j] == sub {
                    bundle.push(j);
                    flags.push(no_residue[j]);
                }
            }
            let res_no = mapping.submap_residue[sub];
            decode_residue(
                &self.setup.residues[res_no],
                &self.setup.books,
                &mut bits,
                half,
                &flags,
                &bundle,
                &mut residue,
            )?;
        }
        for &(mag, ang) in mapping.coupling.iter().rev() {
            inverse_couple_channels(&mut residue, mag, ang);
        }
        let window = make_window(n, self.setup.bs0, mode.block_flag, prev_flag, next_flag);
        let mut time = vec![vec![0.0f32; n]; ch];
        for i in 0..ch {
            if no_residue[i] && floors[i].is_none() {
                continue;
            }
            let mut curve = vec![0.0f32; half];
            if let Some(FloorState::One(state)) = &floors[i] {
                let floor_no = mapping.submap_floor[mapping.mux[i]];
                if let Floor::One(f) = &self.setup.floors[floor_no] {
                    render_floor1(f, state, half, &mut curve);
                }
            }
            for k in 0..half {
                residue[i][k] *= curve[k];
            }
            imdct(&residue[i], &mut time[i]);
            for k in 0..n {
                time[i][k] *= window[k];
            }
        }
        self.emit_overlap(&time, n, mode.block_flag)
    }

    fn synth_silence(
        &mut self,
        n: usize,
        block: bool,
        prev_flag: bool,
        next_flag: bool,
    ) -> Result<usize, AudioError> {
        let window = make_window(n, self.setup.bs0, block, prev_flag, next_flag);
        let ch = self.setup.channels;
        let mut time = vec![vec![0.0f32; n]; ch];
        for i in 0..ch {
            for k in 0..n {
                time[i][k] *= window[k];
            }
        }
        self.emit_overlap(&time, n, block)
    }

    fn emit_overlap(
        &mut self,
        time: &[Vec<f32>],
        n: usize,
        block: bool,
    ) -> Result<usize, AudioError> {
        let ch = self.setup.channels;
        if !self.primed {
            self.prev = time.to_vec();
            self.prev_block = Some(block);
            self.primed = true;
            return Ok(0);
        }
        let prev_n = self.prev[0].len();
        let ret = prev_n / 4 + n / 4;
        let mut planar = vec![vec![0.0f32; ret]; ch];
        for c in 0..ch {
            let prev_center = prev_n / 2;
            let cur_center = n / 2;
            // Overlap from prev center to current center.
            for i in 0..ret {
                let p = prev_center + i;
                let q = cur_center as isize - ret as isize + i as isize;
                let a = if p < prev_n { self.prev[c][p] } else { 0.0 };
                let b = if q >= 0 && (q as usize) < n {
                    time[c][q as usize]
                } else {
                    0.0
                };
                planar[c][i] = a + b;
            }
        }
        if planar.iter().flatten().any(|s| !s.is_finite()) {
            self.pending.clear();
            self.pending_at = 0;
            return Err(damaged("a Vorbis sample is not finite"));
        }
        self.prev = time.to_vec();
        self.prev_block = Some(block);
        self.pending.clear();
        let order = SPEAKERS.get(ch - 1).copied().unwrap_or(&[]);
        self.pending.reserve(ret * ch);
        for i in 0..ret {
            if order.len() == ch {
                for &src in order {
                    self.pending.push(planar[src][i]);
                }
            } else {
                for c in 0..ch {
                    self.pending.push(planar[c][i]);
                }
            }
        }
        Ok(ret)
    }
}

enum FloorState {
    One(Floor1State),
}

struct Floor1State {
    y: Vec<i32>,
}

fn parse_ident(data: &[u8]) -> Result<(usize, u32, usize, usize), AudioError> {
    if data.len() < 30 || data[0] != 1 || &data[1..7] != b"vorbis" {
        return Err(damaged("Vorbis identification header is damaged"));
    }
    let mut bits = LsbBits::new(&data[7..]);
    let version = bits.read(32)?;
    if version != 0 {
        return Err(unsupported("Vorbis version is not 0"));
    }
    let channels = bits.read(8)? as usize;
    let rate = bits.read(32)?;
    let _ = bits.read(32)?;
    let _ = bits.read(32)?;
    let _ = bits.read(32)?;
    let bs0 = 1usize << bits.read(4)?;
    let bs1 = 1usize << bits.read(4)?;
    let framing = bits.read(1)?;
    if channels == 0 || rate == 0 || framing == 0 {
        return Err(damaged("Vorbis identification header is incomplete"));
    }
    if !(64..=8192).contains(&bs0) || !(64..=8192).contains(&bs1) || bs0 > bs1 {
        return Err(damaged("Vorbis block size is not allowed"));
    }
    if channels > 8 {
        return Err(unsupported("too many speakers"));
    }
    Ok((channels, rate, bs0, bs1))
}

fn parse_setup(
    data: &[u8],
    channels: usize,
    sample_rate: u32,
    bs0: usize,
    bs1: usize,
) -> Result<Setup, AudioError> {
    if data.len() < 7 || data[0] != 5 || &data[1..7] != b"vorbis" {
        return Err(damaged("Vorbis setup header is damaged"));
    }
    let mut bits = LsbBits::new(&data[7..]);
    let book_count = bits.read(8)? as usize + 1;
    let mut books = Vec::with_capacity(book_count);
    let mut entry_budget = MAX_CODEBOOK_VALUES;
    for _ in 0..book_count {
        books.push(parse_codebook(&mut bits, &mut entry_budget)?);
    }
    let time_count = bits.read(6)? as usize + 1;
    for _ in 0..time_count {
        if bits.read(16)? != 0 {
            return Err(damaged("Vorbis time-domain transform is not zero"));
        }
    }
    let floor_count = bits.read(6)? as usize + 1;
    let mut floors = Vec::with_capacity(floor_count);
    for _ in 0..floor_count {
        let kind = bits.read(16)?;
        match kind {
            0 => {
                parse_floor0(&mut bits, books.len())?;
                floors.push(Floor::Zero);
            }
            1 => floors.push(Floor::One(parse_floor1(&mut bits, books.len())?)),
            _ => return Err(damaged("Vorbis floor type is not 0 or 1")),
        }
    }
    let residue_count = bits.read(6)? as usize + 1;
    let mut residues = Vec::with_capacity(residue_count);
    for _ in 0..residue_count {
        let kind = bits.read(16)?;
        if kind > 2 {
            return Err(damaged("Vorbis residue type is not 0, 1 or 2"));
        }
        residues.push(parse_residue(&mut bits, kind as u16, books.len())?);
    }
    let mapping_count = bits.read(6)? as usize + 1;
    let mut mappings = Vec::with_capacity(mapping_count);
    for _ in 0..mapping_count {
        if bits.read(16)? != 0 {
            return Err(damaged("Vorbis mapping type is not 0"));
        }
        mappings.push(parse_mapping(
            &mut bits,
            channels,
            floors.len(),
            residues.len(),
        )?);
    }
    let mode_count = bits.read(6)? as usize + 1;
    let mut modes = Vec::with_capacity(mode_count);
    for _ in 0..mode_count {
        let block_flag = bits.read(1)? != 0;
        if bits.read(16)? != 0 || bits.read(16)? != 0 {
            return Err(damaged("Vorbis mode window or transform is not zero"));
        }
        let mapping = bits.read(8)? as usize;
        if mapping >= mappings.len() {
            return Err(damaged("Vorbis mode mapping is out of range"));
        }
        modes.push(Mode {
            block_flag,
            mapping,
        });
    }
    if bits.read(1)? == 0 {
        return Err(damaged("Vorbis setup framing bit is missing"));
    }
    Ok(Setup {
        channels,
        sample_rate,
        bs0,
        bs1,
        books,
        floors,
        residues,
        mappings,
        modes,
    })
}

fn parse_codebook(
    bits: &mut LsbBits<'_>,
    entry_budget: &mut usize,
) -> Result<Codebook, AudioError> {
    let sync = bits.read(8)? | (bits.read(8)? << 8) | (bits.read(8)? << 16);
    if sync != 0x564342 {
        return Err(damaged("Vorbis codebook sync is wrong"));
    }
    let dimensions = bits.read(16)? as usize;
    let entries = bits.read(24)? as usize;
    if dimensions == 0 || entries == 0 || entries > 1_000_000 {
        return Err(damaged("Vorbis codebook size is invalid"));
    }
    *entry_budget = entry_budget
        .checked_sub(entries)
        .ok_or_else(|| damaged("Vorbis codebooks are too large"))?;
    let ordered = bits.read(1)? != 0;
    let mut lengths = vec![0u8; entries];
    if !ordered {
        let sparse = bits.read(1)? != 0;
        for slot in &mut lengths {
            if sparse {
                if bits.read(1)? != 0 {
                    *slot = bits.read(5)? as u8 + 1;
                }
            } else {
                *slot = bits.read(5)? as u8 + 1;
            }
        }
    } else {
        let mut current = 0usize;
        let mut len = bits.read(5)? as u8 + 1;
        while current < entries {
            let nbits = ilog((entries - current) as i32);
            let number = bits.read(nbits)? as usize;
            if current + number > entries {
                return Err(damaged("Vorbis ordered codebook overruns its entries"));
            }
            for slot in &mut lengths[current..current + number] {
                *slot = len;
            }
            current += number;
            len = len.saturating_add(1);
            if len > 32 && current < entries {
                return Err(damaged("Vorbis codeword is longer than 32 bits"));
            }
        }
    }
    let used: Vec<usize> = lengths
        .iter()
        .enumerate()
        .filter(|(_, l)| **l > 0)
        .map(|(i, _)| i)
        .collect();
    let single = if used.len() == 1 {
        if lengths[used[0]] != 1 {
            return Err(damaged("Vorbis single-entry codebook length is not 1"));
        }
        Some(used[0] as u32)
    } else {
        None
    };
    let tree = build_huffman(&lengths)?;
    let lookup_type = bits.read(4)? as u8;
    let mut min_value = 0.0;
    let mut delta_value = 0.0;
    let mut sequence_p = false;
    let mut lookup_values = 0;
    let mut multiplicands = Vec::new();
    if lookup_type > 2 {
        return Err(damaged("Vorbis codebook lookup type is reserved"));
    }
    if lookup_type > 0 {
        min_value = float32_unpack(bits.read(32)?);
        delta_value = float32_unpack(bits.read(32)?);
        if !min_value.is_finite() || !delta_value.is_finite() {
            return Err(damaged("Vorbis codebook values are not finite"));
        }
        let value_bits = bits.read(4)? + 1;
        sequence_p = bits.read(1)? != 0;
        lookup_values = if lookup_type == 1 {
            lookup1_values(entries, dimensions)
        } else {
            entries
                .checked_mul(dimensions)
                .ok_or_else(|| damaged("Vorbis codebook lookup is too large"))?
        };
        // Check before reserving: a failed allocation aborts the process.
        if lookup_values > MAX_CODEBOOK_VALUES
            || lookup_values > bits.bits_left() / value_bits as usize
        {
            return Err(damaged("Vorbis codebook lookup is too large"));
        }
        multiplicands.reserve(lookup_values);
        for _ in 0..lookup_values {
            multiplicands.push(bits.read(value_bits)?);
        }
    }
    Ok(Codebook {
        dimensions,
        tree,
        single,
        lookup_type,
        min_value,
        delta_value,
        sequence_p,
        lookup_values,
        multiplicands,
    })
}

/// Assigns codewords in entry order, each the lowest one still free (Vorbis I
/// section 3.2.1). `marker[len]` is the next free codeword of that length.
fn build_huffman(lengths: &[u8]) -> Result<Vec<HuffNode>, AudioError> {
    let mut tree = vec![HuffNode {
        child: [None, None],
        entry: None,
    }];
    let mut marker = [0u64; 33];
    let mut used = 0usize;
    for (entry, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let len = usize::from(len);
        if len > 32 {
            return Err(damaged("Vorbis codeword is longer than 32 bits"));
        }
        let mut code = marker[len];
        if code >> len != 0 {
            return Err(damaged("Vorbis Huffman tree is overspecified"));
        }
        used += 1;
        insert_huffman(&mut tree, code, len, entry as u32);
        // Claim the codeword in this length and every shorter one.
        for j in (1..=len).rev() {
            if marker[j] & 1 != 0 {
                if j == 1 {
                    marker[1] += 1;
                } else {
                    marker[j] = marker[j - 1] << 1;
                }
                break;
            }
            marker[j] += 1;
        }
        // Move longer lengths out from under the claimed codeword.
        for j in len + 1..33 {
            if marker[j] >> 1 != code {
                break;
            }
            code = marker[j];
            marker[j] = marker[j - 1] << 1;
        }
    }
    // A lone entry of length 1 is the one incomplete tree that is allowed.
    let lone = used == 1 && marker[2] == 2;
    if used > 0 && !lone && (1..33).any(|len| marker[len] & ((1u64 << len) - 1) != 0) {
        return Err(damaged("Vorbis Huffman tree is underspecified"));
    }
    Ok(tree)
}

fn insert_huffman(tree: &mut Vec<HuffNode>, code: u64, len: usize, entry: u32) {
    let mut node = 0usize;
    for shift in (0..len).rev() {
        let bit = ((code >> shift) & 1) as usize;
        node = match tree[node].child[bit] {
            Some(child) => child,
            None => {
                let child = tree.len();
                tree.push(HuffNode {
                    child: [None, None],
                    entry: None,
                });
                tree[node].child[bit] = Some(child);
                child
            }
        };
    }
    tree[node].entry = Some(entry);
}

fn float32_unpack(x: u32) -> f32 {
    let mut mantissa = (x & 0x1f_ffff) as i32;
    let sign = x & 0x8000_0000;
    let exponent = ((x & 0x7fe0_0000) >> 21) as i32;
    if sign != 0 {
        mantissa = -mantissa;
    }
    (mantissa as f32) * 2.0f32.powi(exponent - 788)
}

/// Largest `r` with `r^dimensions <= entries`.
fn lookup1_values(entries: usize, dimensions: usize) -> usize {
    let fits = |r: usize| {
        r.checked_pow(dimensions as u32)
            .is_some_and(|v| v <= entries)
    };
    // The float root is within one of the answer; settle it with integers.
    let mut r = (entries as f64).powf(1.0 / dimensions as f64) as usize;
    while r > 1 && !fits(r) {
        r -= 1;
    }
    while fits(r + 1) {
        r += 1;
    }
    r.max(1)
}

fn parse_floor0(bits: &mut LsbBits<'_>, books: usize) -> Result<(), AudioError> {
    let _ = bits.read(8)?;
    let _ = bits.read(16)?;
    let _ = bits.read(16)?;
    let _ = bits.read(6)?;
    let _ = bits.read(8)?;
    let nbooks = bits.read(4)? as usize + 1;
    for _ in 0..nbooks {
        let b = bits.read(8)? as usize;
        if b >= books {
            return Err(damaged("Vorbis floor 0 book is out of range"));
        }
    }
    Ok(())
}

fn parse_floor1(bits: &mut LsbBits<'_>, books: usize) -> Result<Floor1, AudioError> {
    let partitions = bits.read(5)? as usize;
    let mut partition_class = Vec::with_capacity(partitions);
    let mut maximum_class = 0usize;
    for _ in 0..partitions {
        let c = bits.read(4)? as usize;
        maximum_class = maximum_class.max(c);
        partition_class.push(c);
    }
    let class_count = if partitions == 0 {
        0
    } else {
        maximum_class + 1
    };
    let mut class_dim = Vec::new();
    let mut class_subs = Vec::new();
    let mut class_master = Vec::new();
    let mut subclass_books = Vec::new();
    for _ in 0..class_count {
        class_dim.push(bits.read(3)? as usize + 1);
        let subs = bits.read(2)?;
        class_subs.push(subs);
        if subs != 0 {
            let master = bits.read(8)? as usize;
            if master >= books {
                return Err(damaged("Vorbis floor 1 master book is out of range"));
            }
            class_master.push(master);
        } else {
            class_master.push(0);
        }
        let n = 1usize << subs;
        let mut row = Vec::with_capacity(n);
        for _ in 0..n {
            let b = bits.read(8)? as i32 - 1;
            if b >= books as i32 {
                return Err(damaged("Vorbis floor 1 subclass book is out of range"));
            }
            row.push(b);
        }
        subclass_books.push(row);
    }
    let multiplier = bits.read(2)? + 1;
    let rangebits = bits.read(4)?;
    let mut x_list = vec![0u16, 1u16 << rangebits];
    for i in 0..partitions {
        let class = partition_class[i];
        for _ in 0..class_dim[class] {
            x_list.push(bits.read(rangebits)? as u16);
        }
    }
    if x_list.len() > 65 {
        return Err(damaged("Vorbis floor 1 has too many X values"));
    }
    let mut seen = x_list.clone();
    seen.sort_unstable();
    seen.dedup();
    if seen.len() != x_list.len() {
        return Err(damaged("Vorbis floor 1 X values are not unique"));
    }
    Ok(Floor1 {
        partitions,
        partition_class,
        class_dim,
        class_subs,
        class_master,
        subclass_books,
        multiplier,
        x_list,
    })
}

fn parse_residue(bits: &mut LsbBits<'_>, kind: u16, books: usize) -> Result<Residue, AudioError> {
    let begin = bits.read(24)? as usize;
    let end = bits.read(24)? as usize;
    let partition_size = bits.read(24)? as usize + 1;
    let classifications = bits.read(6)? as usize + 1;
    let classbook = bits.read(8)? as usize;
    if classbook >= books {
        return Err(damaged("Vorbis residue classbook is out of range"));
    }
    let mut cascade = Vec::with_capacity(classifications);
    for _ in 0..classifications {
        let low = bits.read(3)? as u8;
        let high = if bits.read(1)? != 0 {
            bits.read(5)? as u8
        } else {
            0
        };
        cascade.push(high * 8 + low);
    }
    let mut book_rows = Vec::with_capacity(classifications);
    for i in 0..classifications {
        let mut row = [-1i16; 8];
        for j in 0..8 {
            if cascade[i] & (1 << j) != 0 {
                let b = bits.read(8)? as usize;
                if b >= books {
                    return Err(damaged("Vorbis residue book is out of range"));
                }
                row[j] = b as i16;
            }
        }
        book_rows.push(row);
    }
    Ok(Residue {
        kind,
        begin,
        end,
        partition_size,
        classifications,
        classbook,
        books: book_rows,
    })
}

fn parse_mapping(
    bits: &mut LsbBits<'_>,
    channels: usize,
    floors: usize,
    residues: usize,
) -> Result<Mapping, AudioError> {
    let submaps = if bits.read(1)? != 0 {
        bits.read(4)? as usize + 1
    } else {
        1
    };
    let mut coupling = Vec::new();
    if bits.read(1)? != 0 {
        let steps = bits.read(8)? as usize + 1;
        let cbits = ilog(channels as i32 - 1);
        for _ in 0..steps {
            let mag = bits.read(cbits)? as usize;
            let ang = bits.read(cbits)? as usize;
            if mag == ang || mag >= channels || ang >= channels {
                return Err(damaged("Vorbis coupling channels are invalid"));
            }
            coupling.push((mag, ang));
        }
    }
    if bits.read(2)? != 0 {
        return Err(damaged("Vorbis mapping reserved bits are set"));
    }
    let mut mux = vec![0usize; channels];
    if submaps > 1 {
        for slot in &mut mux {
            *slot = bits.read(4)? as usize;
            if *slot >= submaps {
                return Err(damaged("Vorbis channel mux is out of range"));
            }
        }
    }
    let mut submap_floor = Vec::new();
    let mut submap_residue = Vec::new();
    for _ in 0..submaps {
        let _ = bits.read(8)?;
        let floor = bits.read(8)? as usize;
        let residue = bits.read(8)? as usize;
        if floor >= floors || residue >= residues {
            return Err(damaged("Vorbis submap floor or residue is out of range"));
        }
        submap_floor.push(floor);
        submap_residue.push(residue);
    }
    Ok(Mapping {
        submaps,
        mux,
        submap_floor,
        submap_residue,
        coupling,
    })
}

fn decode_floor1(
    floor: &Floor1,
    books: &[Codebook],
    bits: &mut LsbBits<'_>,
    _n: usize,
) -> Result<Option<Floor1State>, AudioError> {
    let nonzero = match bits.read(1) {
        Ok(v) => v != 0,
        Err(_) => return Ok(None),
    };
    if !nonzero {
        return Ok(None);
    }
    let range = [256i32, 128, 86, 64][(floor.multiplier - 1) as usize];
    let mut y = vec![0i32; floor.x_list.len()];
    y[0] = match bits.read(ilog(range - 1)) {
        Ok(v) => v as i32,
        Err(_) => return Ok(None),
    };
    y[1] = match bits.read(ilog(range - 1)) {
        Ok(v) => v as i32,
        Err(_) => return Ok(None),
    };
    let mut offset = 2usize;
    for i in 0..floor.partitions {
        let class = floor.partition_class[i];
        let cdim = floor.class_dim[class];
        let cbits = floor.class_subs[class];
        let csub = (1u32 << cbits) - 1;
        let mut cval = 0u32;
        if cbits > 0 {
            cval = match books[floor.class_master[class]].decode_scalar(bits) {
                Ok(v) => v,
                Err(_) => return Ok(None),
            };
        }
        for j in 0..cdim {
            let book = floor.subclass_books[class][(cval & csub) as usize];
            cval >>= cbits;
            y[j + offset] = if book >= 0 {
                match books[book as usize].decode_scalar(bits) {
                    Ok(v) => v as i32,
                    Err(_) => return Ok(None),
                }
            } else {
                0
            };
        }
        offset += cdim;
    }
    Ok(Some(Floor1State { y }))
}

fn low_neighbor(v: &[u16], x: usize) -> usize {
    let mut best = 0usize;
    let mut best_v = 0u16;
    for n in 0..x {
        if v[n] < v[x] && (n == 0 || v[n] >= best_v) {
            // greatest value less than v[x]
            if v[n] > best_v || best == 0 && v[n] < v[x] {
                best = n;
                best_v = v[n];
            }
        }
    }
    // Correct scan:
    let mut found = 0usize;
    let mut found_set = false;
    for n in 0..x {
        if v[n] < v[x] && (!found_set || v[n] > v[found]) {
            found = n;
            found_set = true;
        }
    }
    let _ = (best, best_v);
    found
}

fn high_neighbor(v: &[u16], x: usize) -> usize {
    let mut found = 0usize;
    let mut found_set = false;
    for n in 0..x {
        if v[n] > v[x] && (!found_set || v[n] < v[found]) {
            found = n;
            found_set = true;
        }
    }
    found
}

fn render_point(x0: i32, y0: i32, x1: i32, y1: i32, x: i32) -> i32 {
    let dy = y1 - y0;
    let adx = x1 - x0;
    if adx == 0 {
        return y0;
    }
    let ady = dy.abs();
    let err = ady * (x - x0);
    let off = err / adx;
    if dy < 0 { y0 - off } else { y0 + off }
}

fn render_line(x0: i32, y0: i32, x1: i32, y1: i32, v: &mut [i32]) {
    let dy = y1 - y0;
    let adx = x1 - x0;
    if adx <= 0 {
        if x0 >= 0 && (x0 as usize) < v.len() {
            v[x0 as usize] = y0;
        }
        return;
    }
    let ady = dy.abs();
    let base = dy / adx;
    let mut y = y0;
    let mut err = 0;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = ady - base.abs() * adx;
    if x0 >= 0 && (x0 as usize) < v.len() {
        v[x0 as usize] = y;
    }
    for x in (x0 + 1)..x1 {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        if x >= 0 && (x as usize) < v.len() {
            v[x as usize] = y;
        }
    }
}

fn render_floor1(floor: &Floor1, state: &Floor1State, n: usize, out: &mut [f32]) {
    let range = [256i32, 128, 86, 64][(floor.multiplier - 1) as usize];
    let values = floor.x_list.len();
    let mut final_y = vec![0i32; values];
    let mut step2 = vec![false; values];
    step2[0] = true;
    step2[1] = true;
    final_y[0] = state.y[0];
    final_y[1] = state.y[1];
    for i in 2..values {
        let low = low_neighbor(&floor.x_list, i);
        let high = high_neighbor(&floor.x_list, i);
        let predicted = render_point(
            i32::from(floor.x_list[low]),
            final_y[low],
            i32::from(floor.x_list[high]),
            final_y[high],
            i32::from(floor.x_list[i]),
        );
        let val = state.y[i];
        let highroom = range - predicted;
        let lowroom = predicted;
        let room = if highroom < lowroom {
            highroom * 2
        } else {
            lowroom * 2
        };
        if val != 0 {
            step2[low] = true;
            step2[high] = true;
            step2[i] = true;
            if val >= room {
                final_y[i] = if highroom > lowroom {
                    val - lowroom + predicted
                } else {
                    predicted - val + highroom - 1
                };
            } else if val & 1 != 0 {
                final_y[i] = predicted - ((val + 1) / 2);
            } else {
                final_y[i] = predicted + (val / 2);
            }
        } else {
            step2[i] = false;
            final_y[i] = predicted;
        }
        final_y[i] = final_y[i].clamp(0, range - 1);
    }
    let mut order: Vec<usize> = (0..values).collect();
    order.sort_by_key(|&i| floor.x_list[i]);
    let mut hx = 0i32;
    let mut lx = 0i32;
    let mut ly = final_y[order[0]] * floor.multiplier as i32;
    let mut hy = ly;
    let mut curve = vec![0i32; n.max(1)];
    for &i in order.iter().skip(1) {
        if step2[i] {
            hy = final_y[i] * floor.multiplier as i32;
            hx = i32::from(floor.x_list[i]);
            render_line(lx, ly, hx, hy, &mut curve);
            lx = hx;
            ly = hy;
        }
    }
    if hx < n as i32 {
        render_line(hx, hy, n as i32, hy, &mut curve);
    }
    for i in 0..n {
        let idx = curve[i].clamp(0, 255) as usize;
        out[i] = FLOOR1_INVERSE_DB[idx];
    }
}

fn decode_residue(
    residue: &Residue,
    books: &[Codebook],
    bits: &mut LsbBits<'_>,
    half: usize,
    do_not: &[bool],
    bundle: &[usize],
    out: &mut [Vec<f32>],
) -> Result<(), AudioError> {
    let ch = bundle.len();
    if ch == 0 {
        return Ok(());
    }
    if residue.kind == 2 {
        if do_not.iter().all(|&f| f) {
            return Ok(());
        }
        let actual = half * ch;
        let begin = residue.begin.min(actual);
        let end = residue.end.min(actual);
        let mut flat = vec![0.0f32; actual];
        decode_residue_vectors(residue, books, bits, begin, end, &mut [flat.as_mut_slice()])?;
        for i in 0..half {
            for j in 0..ch {
                out[bundle[j]][i] = flat[i * ch + j];
            }
        }
        return Ok(());
    }
    // The bundle is in channel order, so this keeps the order of the bitstream.
    let mut vectors: Vec<&mut [f32]> = out
        .iter_mut()
        .enumerate()
        .filter(|(c, _)| {
            bundle
                .iter()
                .zip(do_not)
                .any(|(&b, &skip)| b == *c && !skip)
        })
        .map(|(_, v)| v.as_mut_slice())
        .collect();
    let begin = residue.begin.min(half);
    let end = residue.end.min(half);
    decode_residue_vectors(residue, books, bits, begin, end, &mut vectors)
}

/// Decodes the vectors together: every pass and partition visits each of them
/// before moving on (Vorbis I section 8.6.2). End of packet ends the residue.
fn decode_residue_vectors(
    residue: &Residue,
    books: &[Codebook],
    bits: &mut LsbBits<'_>,
    begin: usize,
    end: usize,
    vectors: &mut [&mut [f32]],
) -> Result<(), AudioError> {
    if end <= begin || vectors.is_empty() {
        return Ok(());
    }
    let classbook = &books[residue.classbook];
    let words = classbook.dimensions;
    let n_to_read = end - begin;
    let partitions = n_to_read / residue.partition_size;
    if partitions == 0 {
        return Ok(());
    }
    let mut classifications = vec![vec![0usize; partitions]; vectors.len()];
    let mut tmp = Vec::new();
    for pass in 0..8 {
        let mut partition_count = 0usize;
        while partition_count < partitions {
            if pass == 0 {
                for classes in &mut classifications {
                    let mut t = match classbook.decode_scalar(bits) {
                        Ok(v) if !bits.eop => v,
                        _ => return Ok(()),
                    };
                    for i in (0..words).rev() {
                        if partition_count + i < partitions {
                            classes[partition_count + i] = (t as usize) % residue.classifications;
                        }
                        t /= residue.classifications as u32;
                    }
                }
            }
            for _ in 0..words {
                if partition_count >= partitions {
                    break;
                }
                let offset = begin + partition_count * residue.partition_size;
                for (vec, classes) in vectors.iter_mut().zip(&classifications) {
                    let vqbook = residue.books[classes[partition_count]][pass];
                    if vqbook >= 0
                        && !decode_partition(
                            residue.kind,
                            &books[vqbook as usize],
                            bits,
                            vec,
                            offset,
                            residue.partition_size,
                            &mut tmp,
                        )
                    {
                        return Ok(());
                    }
                }
                partition_count += 1;
            }
        }
    }
    Ok(())
}

/// Adds one partition into `vec`. Returns `false` when the packet has run out.
fn decode_partition(
    kind: u16,
    book: &Codebook,
    bits: &mut LsbBits<'_>,
    vec: &mut [f32],
    offset: usize,
    n: usize,
    tmp: &mut Vec<f32>,
) -> bool {
    let dim = book.dimensions.max(1);
    tmp.resize(dim, 0.0);
    if kind == 0 {
        let step = n / dim;
        for i in 0..step {
            if book.decode_vq(bits, tmp).is_err() || bits.eop {
                return false;
            }
            for j in 0..dim {
                let at = offset + i + j * step;
                if at < vec.len() {
                    vec[at] += tmp[j];
                }
            }
        }
    } else {
        let mut i = 0usize;
        while i < n {
            if book.decode_vq(bits, tmp).is_err() || bits.eop {
                return false;
            }
            for j in 0..dim {
                if i >= n {
                    break;
                }
                let at = offset + i;
                if at < vec.len() {
                    vec[at] += tmp[j];
                }
                i += 1;
            }
        }
    }
    true
}

fn inverse_couple_channels(residue: &mut [Vec<f32>], mag: usize, ang: usize) {
    let n = residue[mag].len();
    for i in 0..n {
        let m = residue[mag][i];
        let a = residue[ang][i];
        let (new_m, new_a) = if m > 0.0 {
            if a > 0.0 { (m, m - a) } else { (m + a, m) }
        } else if a > 0.0 {
            (m, m + a)
        } else {
            (m - a, m)
        };
        residue[mag][i] = new_m;
        residue[ang][i] = new_a;
    }
}

fn make_window(n: usize, bs0: usize, long: bool, prev: bool, next: bool) -> Vec<f32> {
    let mut w = vec![0.0f32; n];
    let (left_start, left_end, left_n) = if long && !prev {
        (n / 4 - bs0 / 4, n / 4 + bs0 / 4, bs0 / 2)
    } else {
        (0, n / 2, n / 2)
    };
    let (right_start, right_end, right_n) = if long && !next {
        (n * 3 / 4 - bs0 / 4, n * 3 / 4 + bs0 / 4, bs0 / 2)
    } else {
        (n / 2, n, n / 2)
    };
    for i in left_start..left_end {
        let x = (i - left_start) as f32 + 0.5;
        // Slope argument runs from 0 to π/2 across the half-window.
        let s = (std::f32::consts::FRAC_PI_2 * x / left_n as f32).sin();
        w[i] = (std::f32::consts::FRAC_PI_2 * s * s).sin();
    }
    for i in left_end..right_start {
        w[i] = 1.0;
    }
    for i in right_start..right_end {
        let x = (i - right_start) as f32 + 0.5;
        let s =
            (std::f32::consts::FRAC_PI_2 * x / right_n as f32 + std::f32::consts::FRAC_PI_2).sin();
        w[i] = (std::f32::consts::FRAC_PI_2 * s * s).sin();
    }
    w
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
    fn huffman_matches_the_spec_example() {
        // Vorbis I spec section 3.2.1 example lengths.
        let lengths = [2u8, 4, 4, 4, 4, 2, 3, 3];
        let tree = build_huffman(&lengths).unwrap();
        let book = Codebook {
            dimensions: 1,
            tree,
            single: None,
            lookup_type: 0,
            min_value: 0.0,
            delta_value: 0.0,
            sequence_p: false,
            lookup_values: 0,
            multiplicands: Vec::new(),
        };
        // codewords 00, 0100, 0101, 0110, 0111, 10, 110, 111 packed LSB first
        // as a stream of bits in order: 0,0, 0,1,0,0, ...
        let bits_in_order = [
            0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 1, 1, 1, 0, 1, 1, 0, 1, 1, 1,
        ];
        let mut bytes = vec![0u8; 4];
        for (i, bit) in bits_in_order.iter().enumerate() {
            if *bit == 1 {
                bytes[i / 8] |= 1 << (i % 8);
            }
        }
        let mut reader = LsbBits::new(&bytes);
        for expect in 0..8u32 {
            assert_eq!(book.decode_scalar(&mut reader).unwrap(), expect);
        }
    }

    #[test]
    fn tune_vorbis_opens_and_emits_samples() {
        let file = File::open(fixture("tune_vorbis.ogg")).unwrap();
        let mut reader = VorbisReader::open(file, &AudioLimits::for_memory()).unwrap();
        assert_eq!(reader.sample_rate(), 48_000);
        assert_eq!(reader.channels(), 2);
        assert_eq!(reader.length(), Some(96_123));
        let mut all = Vec::new();
        while reader.read(&mut all).unwrap() > 0 {}
        assert!(!all.is_empty());
        assert!(all.iter().all(|s| s.is_finite()));
    }

    /// Packs `(value, width)` fields least-significant bit first.
    fn pack(fields: &[(u32, u32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut at = 0usize;
        for &(value, width) in fields {
            for i in 0..width {
                if at.is_multiple_of(8) {
                    bytes.push(0u8);
                }
                bytes[at / 8] |= (((value >> i) & 1) as u8) << (at % 8);
                at += 1;
            }
        }
        bytes
    }

    fn parse(fields: &[(u32, u32)]) -> Result<Codebook, AudioError> {
        let bytes = pack(fields);
        let mut budget = MAX_CODEBOOK_VALUES;
        parse_codebook(&mut LsbBits::new(&bytes), &mut budget)
    }

    #[test]
    fn oversized_lookup_is_refused_before_allocating() {
        // 65,536 ordered entries of length 16 with 65,535 dimensions.
        let huge = [
            (0x564342, 24),
            (65_535, 16),
            (65_536, 24),
            (1, 1),
            (15, 5),
            (65_536, 17),
            (2, 4),
            (0, 32),
            (0, 32),
            (15, 4),
            (0, 1),
        ];
        assert!(parse(&huge).is_err());
        // Under the hard cap, but the packet holds none of the values.
        let short = [
            (0x564342, 24),
            (65_535, 16),
            (2, 24),
            (0, 1),
            (0, 1),
            (0, 5),
            (0, 5),
            (2, 4),
            (0, 32),
            (0, 32),
            (15, 4),
            (0, 1),
        ];
        assert!(parse(&short).is_err());
    }

    #[test]
    fn non_finite_codebook_values_are_refused() {
        let book = |min: u32| {
            [
                (0x564342, 24),
                (1, 16),
                (2, 24),
                (0, 1),
                (0, 1),
                (0, 5),
                (0, 5),
                (2, 4),
                (min, 32),
                (0, 32),
                (0, 4),
                (0, 1),
                (0, 2),
            ]
        };
        assert!(parse(&book(0)).is_ok());
        assert!(parse(&book((1023 << 21) | 1)).is_err());
    }

    #[test]
    fn lookup1_values_is_the_integer_root() {
        for (entries, dimensions, root) in [
            (1, 1, 1),
            (8, 3, 2),
            (26, 3, 2),
            (27, 3, 3),
            (1_000_000, 1, 1_000_000),
            (1_000_000, 2, 1_000),
            (1_000_000, 65_535, 1),
        ] {
            assert_eq!(lookup1_values(entries, dimensions), root);
        }
    }

    #[test]
    fn huffman_tree_must_be_exactly_full() {
        assert!(build_huffman(&[1, 1, 1]).is_err());
        assert!(build_huffman(&[2, 2]).is_err());
        assert!(build_huffman(&[1]).is_ok());
        assert!(build_huffman(&[0, 0]).is_ok());
        // A quadratic build would not finish on this many entries.
        let tree = build_huffman(&vec![18u8; 1 << 18]).unwrap();
        assert_eq!(tree.len(), (1 << 19) - 1);
    }

    #[test]
    fn non_finite_samples_are_refused() {
        let file = File::open(fixture("tune_vorbis.ogg")).unwrap();
        let mut reader = VorbisReader::open(file, &AudioLimits::for_memory()).unwrap();
        let time = vec![vec![f32::NAN; 256]; 2];
        assert_eq!(reader.emit_overlap(&time, 256, false).unwrap(), 0);
        assert!(reader.emit_overlap(&time, 256, false).is_err());
        assert!(reader.pending.is_empty());
    }

    #[test]
    fn residue_1_interleaves_channels_within_a_partition() {
        let book = |lookup_type: u8, multiplicands: Vec<u32>| Codebook {
            dimensions: 1,
            tree: build_huffman(&[1, 1]).unwrap(),
            single: None,
            lookup_type,
            min_value: 0.0,
            delta_value: 1.0,
            sequence_p: false,
            lookup_values: multiplicands.len(),
            multiplicands,
        };
        let books = [book(0, Vec::new()), book(2, vec![1, 2])];
        let residue = Residue {
            kind: 1,
            begin: 0,
            end: 2,
            partition_size: 1,
            classifications: 1,
            classbook: 0,
            books: vec![[1, -1, -1, -1, -1, -1, -1, -1]],
        };
        // Per partition: a class word per channel, then a value per channel.
        let bytes = pack(&[
            (0, 1),
            (0, 1),
            (0, 1),
            (1, 1),
            (0, 1),
            (0, 1),
            (1, 1),
            (0, 1),
        ]);
        let mut out = vec![vec![0.0f32; 2]; 2];
        decode_residue(
            &residue,
            &books,
            &mut LsbBits::new(&bytes),
            2,
            &[false, false],
            &[0, 1],
            &mut out,
        )
        .unwrap();
        assert_eq!(out, [[1.0, 2.0], [2.0, 1.0]]);
    }
}
