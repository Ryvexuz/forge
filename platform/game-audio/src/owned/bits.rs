//! Bit readers for the in-house audio decoders.
//!
//! FLAC and MP3 pack fields most-significant bit first. Vorbis packs them
//! least-significant bit first. Both readers refuse to invent bits past the
//! end of the slice they were given.

use crate::error::AudioError;

fn truncated() -> AudioError {
    AudioError::DamagedFile("the sound file ends too early".into())
}

fn nonsense() -> AudioError {
    AudioError::DamagedFile("what the sound file says makes no sense".into())
}

/// Most-significant-bit-first reader over a byte slice.
pub struct MsbBits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> MsbBits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub fn bits_left(&self) -> usize {
        self.data.len().saturating_mul(8).saturating_sub(self.bit)
    }

    #[allow(dead_code)]
    pub fn bit_pos(&self) -> usize {
        self.bit
    }

    pub fn aligned(&self) -> bool {
        self.bit.is_multiple_of(8)
    }

    pub fn byte_pos(&self) -> usize {
        self.bit / 8
    }

    pub fn align(&mut self) {
        if !self.aligned() {
            self.bit = (self.bit + 7) & !7;
        }
    }

    pub fn read_bit(&mut self) -> Result<u32, AudioError> {
        if self.bit >= self.data.len() * 8 {
            return Err(truncated());
        }
        let byte = self.data[self.bit / 8];
        let shift = 7 - (self.bit % 8);
        self.bit += 1;
        Ok(u32::from((byte >> shift) & 1))
    }

    pub fn read(&mut self, n: u32) -> Result<u32, AudioError> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(nonsense());
        }
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.read_bit()?;
        }
        Ok(v)
    }

    pub fn read_signed(&mut self, n: u32) -> Result<i32, AudioError> {
        let v = self.read(n)?;
        if n == 0 {
            return Ok(0);
        }
        let shift = 32 - n;
        Ok(((v << shift) as i32) >> shift)
    }

    pub fn read_unary(&mut self) -> Result<u32, AudioError> {
        let mut n = 0u32;
        loop {
            if self.read_bit()? == 1 {
                return Ok(n);
            }
            n = n.checked_add(1).ok_or_else(nonsense)?;
            if n > 1_000_000 {
                return Err(nonsense());
            }
        }
    }

    pub fn skip(&mut self, n: usize) -> Result<(), AudioError> {
        if self.bits_left() < n {
            return Err(truncated());
        }
        self.bit += n;
        Ok(())
    }
}

/// Least-significant-bit-first reader over a byte slice.
///
/// Vorbis treats a read past the end of a packet as end-of-packet, which is
/// sometimes a normal ending. Callers that need a hard error check `eop`.
pub struct LsbBits<'a> {
    data: &'a [u8],
    bit: usize,
    pub eop: bool,
}

impl<'a> LsbBits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit: 0,
            eop: false,
        }
    }

    #[allow(dead_code)]
    pub fn bits_left(&self) -> usize {
        if self.eop {
            0
        } else {
            self.data.len().saturating_mul(8).saturating_sub(self.bit)
        }
    }

    pub fn read_bit(&mut self) -> Result<u32, AudioError> {
        if self.eop || self.bit >= self.data.len() * 8 {
            self.eop = true;
            return Err(truncated());
        }
        let byte = self.data[self.bit / 8];
        let shift = self.bit % 8;
        self.bit += 1;
        Ok(u32::from((byte >> shift) & 1))
    }

    /// Reads `n` bits, or returns end-of-packet. A zero-width read returns 0
    /// unless end-of-packet has already been reached.
    pub fn read(&mut self, n: u32) -> Result<u32, AudioError> {
        if n == 0 {
            if self.eop {
                return Err(truncated());
            }
            return Ok(0);
        }
        if n > 32 {
            return Err(nonsense());
        }
        let mut v = 0u32;
        for i in 0..n {
            v |= self.read_bit()? << i;
        }
        Ok(v)
    }

    #[allow(dead_code)]
    pub fn read_signed(&mut self, n: u32) -> Result<i32, AudioError> {
        let v = self.read(n)?;
        if n == 0 {
            return Ok(0);
        }
        let shift = 32 - n;
        Ok(((v << shift) as i32) >> shift)
    }
}

/// Vorbis `ilog`: position of the highest set bit, 1-based. Zero and negatives give 0.
pub fn ilog(x: i32) -> u32 {
    if x <= 0 {
        0
    } else {
        32 - (x as u32).leading_zeros()
    }
}

pub fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

pub fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Ogg CRC-32: polynomial 0x04c11db7, no reflection, init 0, no final xor.
pub fn crc32_ogg(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}
