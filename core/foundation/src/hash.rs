//! Pure-`std` non-cryptographic checksums and hashes: IEEE CRC-32, Adler-32, FNV-1a 64, and a quick
//! sum of 128 bits for large files.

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

/// Any odd numbers without a pattern. These are digits of pi.
const DIGITS: [u64; 8] = [
    0x243f_6a88_85a3_08d3,
    0x1319_8a2e_0370_7345,
    0xa409_3822_299f_31d1,
    0x082e_fa98_ec4e_6c89,
    0x4528_21e6_38d0_1377,
    0xbe54_66cf_34e9_0c6d,
    0xc0ac_29b7_c97c_50dd,
    0x3f84_d5b5_b547_0917,
];

/// Both halves of a product, which depend on every bit that goes in.
fn folded(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

/// A sum of 128 bits that goes through several gigabytes in a second, for large pictures have to
/// be looked up on every start. Products of neighbours are folded, as in wyhash. It tells pictures
/// apart, and is no protection against somebody who looks for two with the same sum.
#[must_use]
#[inline]
pub fn sum128(bytes: &[u8], start: [u64; 2]) -> [u64; 2] {
    let word = |part: &[u8]| {
        let mut all = [0; 8];
        all[..part.len()].copy_from_slice(part);
        u64::from_le_bytes(all)
    };
    let mut lanes: [u64; 4] = std::array::from_fn(|i| start[i % 2] ^ DIGITS[i]);
    let mut add = |words: [u64; 8]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let [a, b] = [words[i * 2], words[i * 2 + 1]];
            // The sum keeps what a factor of zero would lose.
            *lane = folded(*lane ^ a, b ^ DIGITS[i + 4]).wrapping_add(a.rotate_left(29) ^ b);
        }
    };
    let (whole, rest) = bytes.as_chunks::<64>();
    for part in whole {
        add(std::array::from_fn(|i| word(&part[i * 8..i * 8 + 8])));
    }
    let mut last = [0; 64];
    last[..rest.len()].copy_from_slice(rest);
    add(std::array::from_fn(|i| word(&last[i * 8..i * 8 + 8])));
    let [a, b, c, d] = lanes;
    let length = bytes.len() as u64;
    let one = folded(a ^ DIGITS[0], b ^ length) ^ folded(c ^ DIGITS[1], d);
    let two = folded(a ^ DIGITS[2], c ^ DIGITS[3]) ^ folded(b, d ^ length);
    [
        folded(one ^ DIGITS[5], DIGITS[6]),
        folded(two ^ DIGITS[7], DIGITS[4]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_differ_wherever_a_byte_does() {
        // Starts with no zero, or its first byte alone would be one of the black ones below.
        let bytes: Vec<u8> = (0..200).map(|at| (at * 7 + 1) as u8).collect();
        let mut sums = std::collections::BTreeSet::new();
        let mut add = |bytes: &[u8]| assert!(sums.insert(sum128(bytes, [1, 2])), "{bytes:?}");
        for length in 0..=bytes.len() {
            add(&bytes[..length]);
        }
        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut other = bytes.clone();
                other[at] ^= 1 << bit;
                add(&other);
            }
        }
        // Much of a picture may be black, and two parts of it may trade places.
        for length in 1..200 {
            add(&vec![0; length]);
        }
        let mut turned = bytes.clone();
        turned.swap(3, 70);
        add(&turned);
        turned[..128].rotate_left(64);
        add(&turned);
        // Each bit of the sum is set about half of the time.
        let count = sums.len() as f32;
        for bit in 0..128 {
            let set = sums
                .iter()
                .filter(|sum| sum[bit / 64] >> (bit % 64) & 1 == 1);
            let share = set.count() as f32 / count;
            assert!((0.43..0.57).contains(&share), "{bit}: {share}");
        }
    }
}
