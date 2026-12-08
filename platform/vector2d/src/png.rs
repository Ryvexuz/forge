//! Pure-std PNG decoder (8-bit RGB and RGBA, non-interlaced, all 5 filters, RFC 1950/1951 inflate).
//!
//! Converts decoded straight PNG pixels into premultiplied [`Rgba8Image`] pixels
//! matching the crate-wide alpha invariant.

use std::fmt;

use crate::image::Rgba8Image;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Errors returned by [`decode_png`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PngError {
    InvalidSignature,
    Truncated,
    BadCrc { chunk: [u8; 4] },
    InvalidHeader(String),
    ImageTooLarge { pixels: u64, max_pixels: u64 },
    UnsupportedBitDepth(u8),
    UnsupportedColorType(u8),
    UnsupportedInterlace(u8),
    InvalidZlib(String),
    InvalidDeflate(String),
    UnsupportedFilter(u8),
    BadAdler32,
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSignature => write!(f, "not a valid PNG signature"),
            Self::Truncated => write!(f, "unexpected end of PNG data"),
            Self::BadCrc { chunk } => write!(
                f,
                "CRC mismatch in chunk '{}'",
                String::from_utf8_lossy(chunk)
            ),
            Self::InvalidHeader(msg) => write!(f, "invalid PNG header: {msg}"),
            Self::ImageTooLarge { pixels, max_pixels } => {
                write!(f, "image pixels {pixels} exceed limit {max_pixels}")
            }
            Self::UnsupportedBitDepth(d) => write!(f, "unsupported PNG bit depth: {d}"),
            Self::UnsupportedColorType(c) => write!(f, "unsupported PNG color type: {c}"),
            Self::UnsupportedInterlace(i) => write!(f, "unsupported PNG interlace method: {i}"),
            Self::InvalidZlib(msg) => write!(f, "invalid zlib stream: {msg}"),
            Self::InvalidDeflate(msg) => write!(f, "invalid deflate stream: {msg}"),
            Self::UnsupportedFilter(t) => write!(f, "unsupported PNG scanline filter: {t}"),
            Self::BadAdler32 => write!(f, "zlib Adler-32 checksum mismatch"),
        }
    }
}

impl std::error::Error for PngError {}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut s1 = 1_u32;
    let mut s2 = 0_u32;
    for &b in bytes {
        s1 = (s1 + (b as u32)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> Result<(), PngError> {
        while self.bit_count < n {
            if self.byte_pos >= self.data.len() {
                return Err(PngError::Truncated);
            }
            self.bit_buf |= (self.data[self.byte_pos] as u32) << self.bit_count;
            self.byte_pos += 1;
            self.bit_count += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, PngError> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let mask = (1_u32 << n) - 1;
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let discard = self.bit_count % 8;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn read_aligned_u16_le(&mut self) -> Result<u16, PngError> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_aligned_bytes(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), PngError> {
        self.align_byte();
        // Drain any buffered whole bytes first.
        let mut remaining = len;
        while remaining > 0 && self.bit_count >= 8 {
            out.push((self.bit_buf & 0xff) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
            remaining -= 1;
        }
        if self.byte_pos + remaining > self.data.len() {
            return Err(PngError::Truncated);
        }
        out.extend_from_slice(&self.data[self.byte_pos..self.byte_pos + remaining]);
        self.byte_pos += remaining;
        Ok(())
    }

    fn read_remaining_aligned_u32_be(&mut self) -> Result<u32, PngError> {
        self.align_byte();
        let b0 = self.read_bits(8)?;
        let b1 = self.read_bits(8)?;
        let b2 = self.read_bits(8)?;
        let b3 = self.read_bits(8)?;
        Ok((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
    }
}

const MAX_BITS: usize = 15;

struct HuffTree {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl HuffTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, PngError> {
        let mut counts = [0_u16; MAX_BITS + 1];
        for &len in lengths {
            if (len as usize) > MAX_BITS {
                return Err(PngError::InvalidDeflate("Huffman code length > 15".to_owned()));
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0_u16; MAX_BITS + 1];
        let mut total = 0_u16;
        for bits in 1..=MAX_BITS {
            offsets[bits] = total;
            total = total.saturating_add(counts[bits]);
        }
        let mut symbols = vec![0_u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, PngError> {
        let mut code = 0_i32;
        let mut first = 0_i32;
        let mut index = 0_i32;
        for len in 1..=MAX_BITS {
            code |= reader.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(PngError::InvalidDeflate("invalid Huffman symbol".to_owned()))
    }
}

fn fixed_trees() -> Result<(HuffTree, HuffTree), PngError> {
    let mut lit_lengths = [0_u8; 288];
    for len in &mut lit_lengths[..=143] {
        *len = 8;
    }
    for len in &mut lit_lengths[144..=255] {
        *len = 9;
    }
    for len in &mut lit_lengths[256..=279] {
        *len = 7;
    }
    for len in &mut lit_lengths[280..=287] {
        *len = 8;
    }
    let dist_lengths = [5_u8; 32];
    Ok((
        HuffTree::from_lengths(&lit_lengths)?,
        HuffTree::from_lengths(&dist_lengths)?,
    ))
}

fn read_dynamic_trees(reader: &mut BitReader<'_>) -> Result<(HuffTree, HuffTree), PngError> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = (reader.read_bits(5)? as usize) + 257;
    let hdist = (reader.read_bits(5)? as usize) + 1;
    let hclen = (reader.read_bits(4)? as usize) + 4;
    if hlit > 286 || hdist > 30 {
        return Err(PngError::InvalidDeflate("HLIT/HDIST out of range".to_owned()));
    }

    let mut cl_lengths = [0_u8; 19];
    for &idx in ORDER.iter().take(hclen) {
        cl_lengths[idx] = reader.read_bits(3)? as u8;
    }
    let cl_tree = HuffTree::from_lengths(&cl_lengths)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_tree.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| PngError::InvalidDeflate("repeat with no previous length".to_owned()))?;
                let repeat = (reader.read_bits(2)? as usize) + 3;
                for _ in 0..repeat {
                    lengths.push(prev);
                }
            }
            17 => {
                let repeat = (reader.read_bits(3)? as usize) + 3;
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = (reader.read_bits(7)? as usize) + 11;
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => {
                return Err(PngError::InvalidDeflate("invalid code-length symbol".to_owned()));
            }
        }
    }
    if lengths.len() != total {
        return Err(PngError::InvalidDeflate("dynamic code lengths overflow".to_owned()));
    }
    let lit_tree = HuffTree::from_lengths(&lengths[..hlit])?;
    let dist_tree = HuffTree::from_lengths(&lengths[hlit..])?;
    Ok((lit_tree, dist_tree))
}

fn inflate_zlib(zlib_bytes: &[u8], expected_len: usize) -> Result<Vec<u8>, PngError> {
    if zlib_bytes.len() < 6 {
        return Err(PngError::Truncated);
    }
    let cmf = zlib_bytes[0];
    let flg = zlib_bytes[1];
    if (cmf & 0x0F) != 8 {
        return Err(PngError::InvalidZlib("compression method is not deflate".to_owned()));
    }
    if !(((cmf as u16) * 256 + (flg as u16)).is_multiple_of(31)) {
        return Err(PngError::InvalidZlib("zlib FCHECK failed".to_owned()));
    }
    if (flg & 0x20) != 0 {
        return Err(PngError::InvalidZlib("preset dictionary not supported".to_owned()));
    }

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
        1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut reader = BitReader::new(&zlib_bytes[2..]);
    let mut out = Vec::with_capacity(expected_len);

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let len = reader.read_aligned_u16_le()?;
                let nlen = reader.read_aligned_u16_le()?;
                if len ^ nlen != 0xFFFF {
                    return Err(PngError::InvalidDeflate("stored block LEN/NLEN mismatch".to_owned()));
                }
                if out.len() + (len as usize) > expected_len + 1024 {
                    return Err(PngError::InvalidDeflate("inflated output exceeds expected scanlines".to_owned()));
                }
                reader.read_aligned_bytes(len as usize, &mut out)?;
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    fixed_trees()?
                } else {
                    read_dynamic_trees(&mut reader)?
                };
                loop {
                    let sym = lit_tree.decode(&mut reader)?;
                    if sym < 256 {
                        if out.len() >= expected_len + 1024 {
                            return Err(PngError::InvalidDeflate("inflated output exceeds expected scanlines".to_owned()));
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let l_idx = (sym - 257) as usize;
                        if l_idx >= LEN_BASE.len() {
                            return Err(PngError::InvalidDeflate("invalid length symbol".to_owned()));
                        }
                        let length = (LEN_BASE[l_idx] as usize)
                            + (reader.read_bits(LEN_EXTRA[l_idx])? as usize);
                        let d_sym = dist_tree.decode(&mut reader)? as usize;
                        if d_sym >= DIST_BASE.len() {
                            return Err(PngError::InvalidDeflate("invalid distance symbol".to_owned()));
                        }
                        let dist = (DIST_BASE[d_sym] as usize)
                            + (reader.read_bits(DIST_EXTRA[d_sym])? as usize);
                        if dist == 0 || dist > out.len() {
                            return Err(PngError::InvalidDeflate("distance before start of output".to_owned()));
                        }
                        if out.len() + length > expected_len + 1024 {
                            return Err(PngError::InvalidDeflate("inflated output exceeds expected scanlines".to_owned()));
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err(PngError::InvalidDeflate("reserved block type 3".to_owned())),
        }
        if bfinal == 1 {
            break;
        }
    }

    let expected_adler = reader.read_remaining_aligned_u32_be()?;
    if adler32(&out) != expected_adler {
        return Err(PngError::BadAdler32);
    }
    Ok(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Decodes a PNG byte slice into a premultiplied [`Rgba8Image`], enforcing `max_pixels`.
pub fn decode_png(bytes: &[u8], max_pixels: u64) -> Result<Rgba8Image, PngError> {
    if bytes.len() < PNG_SIG.len() || bytes[..8] != PNG_SIG {
        return Err(PngError::InvalidSignature);
    }

    let mut pos = 8_usize;
    let mut ihdr: Option<(u32, u32, u8, u8)> = None;
    let mut idat_data = Vec::new();
    let mut saw_iend = false;

    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err(PngError::Truncated);
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type: [u8; 4] = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        pos += 8;
        if pos.checked_add(len).and_then(|p| p.checked_add(4)).is_none_or(|end| end > bytes.len())
        {
            return Err(PngError::Truncated);
        }
        let data = &bytes[pos..pos + len];
        let expected_crc = u32::from_be_bytes([
            bytes[pos + len],
            bytes[pos + len + 1],
            bytes[pos + len + 2],
            bytes[pos + len + 3],
        ]);
        let mut crc_input = Vec::with_capacity(4 + len);
        crc_input.extend_from_slice(&chunk_type);
        crc_input.extend_from_slice(data);
        if crc32(&crc_input) != expected_crc {
            return Err(PngError::BadCrc { chunk: chunk_type });
        }
        pos += len + 4;

        match &chunk_type {
            b"IHDR" => {
                if ihdr.is_some() || data.len() != 13 {
                    return Err(PngError::InvalidHeader("bad IHDR chunk".to_owned()));
                }
                let w = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let h = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let bit_depth = data[8];
                let color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];
                if w == 0 || h == 0 {
                    return Err(PngError::InvalidHeader("zero image dimension".to_owned()));
                }
                let pixels = (w as u64) * (h as u64);
                if pixels > max_pixels {
                    return Err(PngError::ImageTooLarge { pixels, max_pixels });
                }
                if bit_depth != 8 {
                    return Err(PngError::UnsupportedBitDepth(bit_depth));
                }
                if color_type != 2 && color_type != 6 {
                    return Err(PngError::UnsupportedColorType(color_type));
                }
                if compression != 0 || filter != 0 {
                    return Err(PngError::InvalidHeader(
                        "unsupported compression or filter method".to_owned(),
                    ));
                }
                if interlace != 0 {
                    return Err(PngError::UnsupportedInterlace(interlace));
                }
                ihdr = Some((w, h, bit_depth, color_type));
            }
            b"IDAT" => {
                if ihdr.is_none() {
                    return Err(PngError::InvalidHeader("IDAT before IHDR".to_owned()));
                }
                idat_data.extend_from_slice(data);
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    if !saw_iend {
        return Err(PngError::Truncated);
    }
    let (width, height, _, color_type) =
        ihdr.ok_or_else(|| PngError::InvalidHeader("missing IHDR".to_owned()))?;
    if idat_data.is_empty() {
        return Err(PngError::Truncated);
    }

    let bpp: usize = if color_type == 2 { 3 } else { 4 };
    let stride = (width as usize) * bpp;
    let raw_expected = (height as usize) * (1 + stride);
    let raw = inflate_zlib(&idat_data, raw_expected)?;
    if raw.len() != raw_expected {
        return Err(PngError::Truncated);
    }

    let mut prev_row = vec![0_u8; stride];
    let mut curr_row = vec![0_u8; stride];
    let mut img = Rgba8Image::new(width, height);

    for y in 0..(height as usize) {
        let row_start = y * (1 + stride);
        let filter_type = raw[row_start];
        let src = &raw[row_start + 1..row_start + 1 + stride];

        match filter_type {
            0 => curr_row.copy_from_slice(src),
            1 => {
                for i in 0..stride {
                    let a = if i >= bpp { curr_row[i - bpp] } else { 0 };
                    curr_row[i] = src[i].wrapping_add(a);
                }
            }
            2 => {
                for i in 0..stride {
                    curr_row[i] = src[i].wrapping_add(prev_row[i]);
                }
            }
            3 => {
                for i in 0..stride {
                    let a = if i >= bpp { curr_row[i - bpp] as u16 } else { 0 };
                    let b = prev_row[i] as u16;
                    curr_row[i] = src[i].wrapping_add(((a + b) >> 1) as u8);
                }
            }
            4 => {
                for i in 0..stride {
                    let a = if i >= bpp { curr_row[i - bpp] } else { 0 };
                    let b = prev_row[i];
                    let c = if i >= bpp { prev_row[i - bpp] } else { 0 };
                    curr_row[i] = src[i].wrapping_add(paeth(a, b, c));
                }
            }
            other => return Err(PngError::UnsupportedFilter(other)),
        }

        let dst_row = y * (width as usize) * 4;
        if bpp == 3 {
            for x in 0..(width as usize) {
                let s = x * 3;
                let d = dst_row + x * 4;
                img.data[d] = curr_row[s];
                img.data[d + 1] = curr_row[s + 1];
                img.data[d + 2] = curr_row[s + 2];
                img.data[d + 3] = 255;
            }
        } else {
            for x in 0..(width as usize) {
                let s = x * 4;
                let d = dst_row + x * 4;
                let a = curr_row[s + 3];
                if a == 255 {
                    img.data[d..d + 4].copy_from_slice(&curr_row[s..s + 4]);
                } else if a == 0 {
                    img.data[d..d + 4].fill(0);
                } else {
                    let a16 = a as u16;
                    img.data[d] = ((curr_row[s] as u16 * a16 + 127) / 255) as u8;
                    img.data[d + 1] = ((curr_row[s + 1] as u16 * a16 + 127) / 255) as u8;
                    img.data[d + 2] = ((curr_row[s + 2] as u16 * a16 + 127) / 255) as u8;
                    img.data[d + 3] = a;
                }
            }
        }
        prev_row.copy_from_slice(&curr_row);
    }

    Ok(img)
}
