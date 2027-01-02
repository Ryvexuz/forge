//! zlib (RFC 1950) wrapping DEFLATE (RFC 1951).

use crate::error::{Error, malformed};
use foundation::hash::adler32;

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            n: 0,
        }
    }

    fn fill(&mut self, need: u32) -> Result<(), Error> {
        while self.n < need {
            let b = *self
                .data
                .get(self.pos)
                .ok_or_else(|| malformed("deflate stream ended early"))?;
            self.pos += 1;
            self.buf |= u32::from(b) << self.n;
            self.n += 8;
        }
        Ok(())
    }

    fn take(&mut self, k: u32) -> Result<u32, Error> {
        if k == 0 {
            return Ok(0);
        }
        self.fill(k)?;
        let v = self.buf & ((1 << k) - 1);
        self.buf >>= k;
        self.n -= k;
        Ok(v)
    }

    fn align(&mut self) {
        let drop = self.n % 8;
        self.buf >>= drop;
        self.n -= drop;
    }
}

struct Huff {
    /// counts[len] = number of codes of that length
    counts: [u16; 16],
    /// symbols in code order
    symbols: Vec<u16>,
}

impl Huff {
    fn from_lengths(lengths: &[u8]) -> Result<Self, Error> {
        let mut counts = [0_u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err(malformed("Huffman code length > 15"));
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut left = 1_i32;
        for len in 1..=15 {
            left <<= 1;
            left -= i32::from(counts[len]);
            if left < 0 {
                return Err(malformed("oversubscribed Huffman tree"));
            }
        }
        let mut offs = [0_u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + counts[len];
        }
        let mut symbols = vec![0_u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let i = offs[len as usize] as usize;
                symbols[i] = sym as u16;
                offs[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, Error> {
        let mut code = 0_i32;
        let mut first = 0_i32;
        let mut index = 0_i32;
        for len in 1..=15 {
            code |= bits.take(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - first < count {
                let sym = self.symbols[(index + (code - first)) as usize];
                return Ok(sym);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(malformed("invalid Huffman code"))
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn fixed_lit() -> Huff {
    let mut lengths = [0_u8; 288];
    lengths[..144].fill(8);
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths[280..].fill(8);
    Huff::from_lengths(&lengths).expect("fixed lit tree")
}

fn fixed_dist() -> Huff {
    Huff::from_lengths(&[5_u8; 30]).expect("fixed dist tree")
}

fn inflate_block(
    bits: &mut Bits<'_>,
    lit: &Huff,
    dist: &Huff,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), Error> {
    loop {
        let sym = lit.decode(bits)?;
        if sym < 256 {
            if out.len() >= max_out {
                return Err(malformed("inflated data exceeds limit"));
            }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let idx = (sym - 257) as usize;
            if idx >= LEN_BASE.len() {
                return Err(malformed("invalid length symbol"));
            }
            let len = LEN_BASE[idx] as usize + bits.take(u32::from(LEN_EXTRA[idx]))? as usize;
            let dsym = dist.decode(bits)? as usize;
            if dsym >= DIST_BASE.len() {
                return Err(malformed("invalid distance symbol"));
            }
            let dist_n =
                DIST_BASE[dsym] as usize + bits.take(u32::from(DIST_EXTRA[dsym]))? as usize;
            if dist_n == 0 || dist_n > out.len() {
                return Err(malformed("distance past start of output"));
            }
            if out.len() + len > max_out {
                return Err(malformed("inflated data exceeds limit"));
            }
            for _ in 0..len {
                let b = out[out.len() - dist_n];
                out.push(b);
            }
        }
    }
}

fn dynamic_trees(bits: &mut Bits<'_>) -> Result<(Huff, Huff), Error> {
    let hlit = bits.take(5)? as usize + 257;
    let hdist = bits.take(5)? as usize + 1;
    let hclen = bits.take(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(malformed("invalid dynamic Huffman counts"));
    }
    let mut clen = [0_u8; 19];
    for i in 0..hclen {
        clen[CLEN_ORDER[i]] = bits.take(3)? as u8;
    }
    let clen_huff = Huff::from_lengths(&clen)?;
    let mut lengths = vec![0_u8; hlit + hdist];
    let mut i = 0;
    while i < lengths.len() {
        let sym = clen_huff.decode(bits)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err(malformed("repeat without previous length"));
                }
                let n = bits.take(2)? as usize + 3;
                if i + n > lengths.len() {
                    return Err(malformed("length repeat overflow"));
                }
                let prev = lengths[i - 1];
                for _ in 0..n {
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let n = bits.take(3)? as usize + 3;
                if i + n > lengths.len() {
                    return Err(malformed("zero repeat overflow"));
                }
                i += n;
            }
            18 => {
                let n = bits.take(7)? as usize + 11;
                if i + n > lengths.len() {
                    return Err(malformed("long zero repeat overflow"));
                }
                i += n;
            }
            _ => return Err(malformed("invalid code-length symbol")),
        }
    }
    let lit = Huff::from_lengths(&lengths[..hlit])?;
    let dist = Huff::from_lengths(&lengths[hlit..])?;
    Ok((lit, dist))
}

/// Inflate a zlib stream. `max_out` caps decompressed size against bombs.
pub fn zlib_inflate(input: &[u8], max_out: usize) -> Result<Vec<u8>, Error> {
    if input.len() < 6 {
        return Err(malformed("zlib stream too short"));
    }
    let cmf = input[0];
    let flg = input[1];
    if cmf & 0x0f != 8 {
        return Err(malformed("zlib compression method is not deflate"));
    }
    if (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(malformed("zlib header check bits are wrong"));
    }
    if flg & 0x20 != 0 {
        return Err(malformed("zlib preset dictionary is not supported"));
    }
    let deflate = &input[2..input.len() - 4];
    let expect = u32::from_be_bytes(input[input.len() - 4..].try_into().unwrap());
    let mut bits = Bits::new(deflate);
    let mut out = Vec::new();
    loop {
        let last = bits.take(1)?;
        let kind = bits.take(2)?;
        match kind {
            0 => {
                bits.align();
                let len = bits.take(16)? as usize;
                let nlen = bits.take(16)? as usize;
                if len ^ 0xffff != nlen {
                    return Err(malformed("stored block length check failed"));
                }
                if out.len() + len > max_out {
                    return Err(malformed("inflated data exceeds limit"));
                }
                for _ in 0..len {
                    out.push(bits.take(8)? as u8);
                }
            }
            1 => inflate_block(&mut bits, &fixed_lit(), &fixed_dist(), &mut out, max_out)?,
            2 => {
                let (lit, dist) = dynamic_trees(&mut bits)?;
                inflate_block(&mut bits, &lit, &dist, &mut out, max_out)?;
            }
            _ => return Err(malformed("invalid deflate block type")),
        }
        if last == 1 {
            break;
        }
    }
    if adler32(&out) != expect {
        return Err(malformed("zlib Adler-32 checksum mismatch"));
    }
    Ok(out)
}
