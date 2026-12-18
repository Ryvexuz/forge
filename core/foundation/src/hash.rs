//! Pure-`std` non-cryptographic checksums and hashes: IEEE CRC-32, Adler-32, and FNV-1a 64.

/// Computes IEEE 802.3 / ISO 3309 CRC-32 (`0xEDB88320` reflected polynomial).
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320_u32 & mask);
        }
    }
    !crc
}

/// Computes RFC 1950 Adler-32 checksum.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1 = 1_u32;
    let mut s2 = 0_u32;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

/// FNV-1a 64 offset basis (`0xcbf29ce484222325`).
pub const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a 64 prime (`0x100000001b3`).
pub const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Continues a 64-bit FNV-1a hash from `state` over `bytes` and returns the new state.
///
/// `fnv1a64_update(FNV1A64_OFFSET, bytes) == fnv1a64(bytes)`, and feeding a byte string in
/// pieces gives the same result as feeding it whole.
#[must_use]
pub fn fnv1a64_update(state: u64, bytes: &[u8]) -> u64 {
    let mut h = state;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

/// Computes 64-bit FNV-1a hash.
#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_update(FNV1A64_OFFSET, bytes)
}

/// Streaming 64-bit FNV-1a hasher; `update` calls in any split give the same result as
/// [`fnv1a64`] over the concatenated bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fnv1a64Hasher {
    state: u64,
}

impl Default for Fnv1a64Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a64Hasher {
    /// Starts at the FNV-1a 64 offset basis.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: FNV1A64_OFFSET,
        }
    }

    /// Feeds `bytes` into the hash.
    pub fn update(&mut self, bytes: &[u8]) {
        self.state = fnv1a64_update(self.state, bytes);
    }

    /// Returns the current hash value. The hasher stays usable.
    #[must_use]
    pub const fn finish(&self) -> u64 {
        self.state
    }
}
