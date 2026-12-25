//! Numbers in as few bits as they need.

/// Appends bits, the lowest first.
#[derive(Clone, Debug, Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    /// Bits in use.
    len: usize,
}

/// The data ended too early or has a value that no writer makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfBits;

impl std::fmt::Display for OutOfBits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the packet is damaged")
    }
}

impl std::error::Error for OutOfBits {}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bits written so far.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Goes back to an earlier length.
    pub fn truncate(&mut self, len: usize) {
        if len < self.len {
            self.len = len;
            self.bytes.truncate(len.div_ceil(8));
            if !len.is_multiple_of(8)
                && let Some(last) = self.bytes.last_mut()
            {
                *last &= (1 << (len % 8)) - 1;
            }
        }
    }

    /// The lowest `count` bits of `value`, at most 64.
    pub fn bits(&mut self, mut value: u64, count: u32) {
        let mut left = count.min(64) as usize;
        while left > 0 {
            let used = self.len % 8;
            if used == 0 {
                self.bytes.push(0);
            }
            let take = left.min(8 - used);
            if let Some(last) = self.bytes.last_mut() {
                *last |= ((value & ((1 << take) - 1)) as u8) << used;
            }
            value >>= take;
            self.len += take;
            left -= take;
        }
    }

    pub fn flag(&mut self, value: bool) {
        self.bits(u64::from(value), 1);
    }

    /// Small numbers take few bits: groups of `group` bits, each with one bit that says whether
    /// another follows.
    pub fn varint(&mut self, mut value: u64, group: u32) {
        loop {
            self.bits(value, group);
            value = value.checked_shr(group).unwrap_or(0);
            self.flag(value != 0);
            if value == 0 {
                return;
            }
        }
    }

    /// Like [`Self::varint`], for numbers that are near zero on either side.
    pub fn signed(&mut self, value: i64, group: u32) {
        self.varint(((value << 1) ^ (value >> 63)) as u64, group);
    }

    pub fn f32(&mut self, value: f32) {
        self.bits(u64::from(value.to_bits()), 32);
    }

    pub fn f64(&mut self, value: f64) {
        self.bits(value.to_bits(), 64);
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.bits(u64::from(*byte), 8);
        }
    }

    /// Bytes with their number in front.
    pub fn block(&mut self, bytes: &[u8]) {
        self.varint(bytes.len() as u64, 7);
        self.raw(bytes);
    }

    pub fn text(&mut self, text: &str) {
        self.block(text.as_bytes());
    }

    /// Appends what another writer has.
    pub fn append(&mut self, other: &Self) {
        let mut left = other.len;
        for byte in &other.bytes {
            let count = left.min(8);
            self.bits(u64::from(*byte), count as u32);
            left -= count;
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Reads what a [`BitWriter`] wrote. Damaged data gives errors and never more memory than it is
/// long itself.
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

type Result<T> = std::result::Result<T, OutOfBits>;

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// Bits that are left, with those that fill up the last byte.
    pub fn left(&self) -> usize {
        self.bytes.len() * 8 - self.at
    }

    pub fn bits(&mut self, count: u32) -> Result<u64> {
        let count = count.min(64) as usize;
        if count > self.left() {
            return Err(OutOfBits);
        }
        let mut value = 0;
        let mut got = 0;
        while got < count {
            let used = self.at % 8;
            let take = (count - got).min(8 - used);
            let part = (self.bytes[self.at / 8] >> used) & (((1_u16 << take) - 1) as u8);
            value |= u64::from(part) << got;
            got += take;
            self.at += take;
        }
        Ok(value)
    }

    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.bits(1)? != 0)
    }

    pub fn varint(&mut self, group: u32) -> Result<u64> {
        let mut value = 0_u64;
        let mut shift = 0;
        loop {
            let part = self.bits(group)?;
            // The last group may stick out, but only with zeros.
            if shift >= 64 || (part << shift) >> shift != part {
                return Err(OutOfBits);
            }
            value |= part << shift;
            if !self.flag()? {
                return Ok(value);
            }
            shift += group;
        }
    }

    pub fn signed(&mut self, group: u32) -> Result<i64> {
        let value = self.varint(group)?;
        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.bits(32)? as u32))
    }

    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.bits(64)?))
    }

    pub fn raw(&mut self, count: usize) -> Result<Vec<u8>> {
        if count.checked_mul(8).is_none_or(|bits| bits > self.left()) {
            return Err(OutOfBits);
        }
        (0..count).map(|_| Ok(self.bits(8)? as u8)).collect()
    }

    pub fn block(&mut self) -> Result<Vec<u8>> {
        let count = usize::try_from(self.varint(7)?).map_err(|_| OutOfBits)?;
        self.raw(count)
    }

    pub fn text(&mut self) -> Result<String> {
        String::from_utf8(self.block()?).map_err(|_| OutOfBits)
    }
}

#[cfg(test)]
mod tests {
    use foundation::rng::Rng;

    use super::*;

    #[test]
    fn everything_comes_back() {
        let mut out = BitWriter::new();
        out.flag(true);
        out.bits(0b1011, 4);
        for value in [0, 1, 31, 32, 1 << 40, u64::MAX] {
            out.varint(value, 5);
            out.bits(value, 64);
        }
        for value in [0, -1, 1, 77, -4096, i64::MIN, i64::MAX] {
            out.signed(value, 6);
        }
        out.f32(-1.5);
        out.f64(1e300);
        out.text("Grüße");
        let mut again = BitWriter::new();
        again.bits(5, 3);
        again.append(&out);

        let bytes = again.into_bytes();
        let mut read = BitReader::new(&bytes);
        assert_eq!(read.bits(3), Ok(5));
        assert_eq!(read.flag(), Ok(true));
        assert_eq!(read.bits(4), Ok(0b1011));
        for value in [0, 1, 31, 32, 1 << 40, u64::MAX] {
            assert_eq!(read.varint(5), Ok(value));
            assert_eq!(read.bits(64), Ok(value));
        }
        for value in [0, -1, 1, 77, -4096, i64::MIN, i64::MAX] {
            assert_eq!(read.signed(6), Ok(value));
        }
        assert_eq!(read.f32(), Ok(-1.5));
        assert_eq!(read.f64(), Ok(1e300));
        assert_eq!(read.text().as_deref(), Ok("Grüße"));
        assert!(read.left() < 8);
        assert_eq!(read.bits(8), Err(OutOfBits));
    }

    #[test]
    fn going_back_leaves_no_trace() {
        let mut out = BitWriter::new();
        out.bits(0b101, 3);
        out.bits(u64::MAX, 40);
        out.truncate(3);
        out.bits(0, 5);
        assert_eq!(out.as_bytes(), [0b101]);
        out.truncate(0);
        assert!(out.is_empty() && out.as_bytes().is_empty());
    }

    #[test]
    fn noise_gives_errors_and_nothing_worse() {
        let mut rng = Rng::from_seed(7);
        for _ in 0..20_000 {
            let bytes: Vec<u8> = (0..rng.gen_range_usize(24))
                .map(|_| rng.next_u64() as u8)
                .collect();
            let mut read = BitReader::new(&bytes);
            let before = read.left();
            let _ = match rng.gen_range_usize(5) {
                0 => read.varint(1 + rng.gen_range_usize(12) as u32).map(|_| ()),
                1 => read.signed(7).map(|_| ()),
                2 => read.block().map(|_| ()),
                3 => read.text().map(|_| ()),
                _ => read.f64().map(|_| ()),
            };
            assert!(read.left() <= before);
        }
    }
}
