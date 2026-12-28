//! SHA-256 (FIPS 180-4) with nothing but `std`. On x86-64 processors with instructions for it those are
//! used, which is what makes it possible to check every file of a large game on each start.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const INITIAL_STATE: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Incremental pure-`std` SHA-256 hasher (FIPS 180-4).
#[derive(Clone)]
pub struct Sha256Hasher {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: INITIAL_STATE,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                compress(&mut self.state, &self.buffer);
                self.buffer_len = 0;
            }
        }
        let (blocks, rest) = data.split_at(data.len() / 64 * 64);
        compress(&mut self.state, blocks);
        data = rest;
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        let rem_len = self.buffer_len;
        let mut tail = [0u8; 128];
        tail[..rem_len].copy_from_slice(&self.buffer[..rem_len]);
        tail[rem_len] = 0x80;

        let padded_len = if rem_len + 1 + 8 <= 64 { 64 } else { 128 };
        tail[padded_len - 8..padded_len].copy_from_slice(&bit_len.to_be_bytes());

        compress(&mut self.state, &tail[..padded_len]);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    #[must_use]
    pub fn finalize_hex(self) -> String {
        digest_to_hex(self.finalize())
    }
}

/// Formats a 32-byte digest as lowercase hexadecimal.
#[must_use]
pub fn digest_to_hex(digest: [u8; 32]) -> String {
    bytes_to_hex(&digest)
}

/// Formats arbitrary bytes as lowercase hexadecimal.
#[must_use]
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Streams bytes from `reader` in 64 KiB chunks and returns `(total_bytes, sha256_hex)`.
pub fn sha256_reader<R: std::io::Read>(reader: &mut R) -> std::io::Result<(u64, String)> {
    let mut hasher = Sha256Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize_hex()))
}

/// Computes the SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Computes the lowercase 64-character hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest_to_hex(sha256(bytes))
}

/// Takes in whole blocks of 64 bytes, in the quickest way that the processor has.
fn compress(state: &mut [u32; 8], blocks: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    if x86::is_there() {
        // SAFETY: the processor has all that it needs.
        unsafe { x86::compress(state, blocks) };
        return;
    }
    compress_plainly(state, blocks);
}

fn compress_plainly(state: &mut [u32; 8], blocks: &[u8]) {
    for block in blocks.as_chunks::<64>().0 {
        compress_block(state, block);
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::K;
    use std::arch::is_x86_feature_detected;
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_alignr_epi8, _mm_extract_epi32, _mm_loadu_si128, _mm_set_epi32,
        _mm_set_epi64x, _mm_sha256msg1_epu32, _mm_sha256msg2_epu32, _mm_sha256rnds2_epu32,
        _mm_shuffle_epi8, _mm_shuffle_epi32,
    };

    pub(super) fn is_there() -> bool {
        is_x86_feature_detected!("sha")
            && is_x86_feature_detected!("ssse3")
            && is_x86_feature_detected!("sse4.1")
    }

    /// Four rounds at a time.
    #[target_feature(enable = "sha,ssse3,sse4.1")]
    pub(super) fn compress(state: &mut [u32; 8], blocks: &[u8]) {
        // Words are stored with their highest byte first.
        let order = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);
        let [a, b, c, d, e, f, g, h] = state.map(u32::cast_signed);
        // This is how the instructions want them.
        let mut abef = _mm_set_epi32(a, b, e, f);
        let mut cdgh = _mm_set_epi32(c, d, g, h);
        for block in blocks.as_chunks::<64>().0 {
            let before = (abef, cdgh);
            let (parts, _) = block.as_chunks::<16>();
            let mut words: [__m128i; 4] =
                std::array::from_fn(|i| _mm_shuffle_epi8(load(&parts[i]), order));
            for (i, keys) in K.as_chunks::<4>().0.iter().enumerate() {
                if i >= 4 {
                    // The next four words from the sixteen before them.
                    let [w0, w1, w2, w3] = std::array::from_fn(|k| words[(i + k) % 4]);
                    let sum =
                        _mm_add_epi32(_mm_sha256msg1_epu32(w0, w1), _mm_alignr_epi8(w3, w2, 4));
                    words[i % 4] = _mm_sha256msg2_epu32(sum, w3);
                }
                let [k0, k1, k2, k3] = keys.map(u32::cast_signed);
                let sum = _mm_add_epi32(words[i % 4], _mm_set_epi32(k3, k2, k1, k0));
                // Each does two rounds, after which the older half is the newer one.
                cdgh = _mm_sha256rnds2_epu32(cdgh, abef, sum);
                abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32(sum, 0x0e));
            }
            abef = _mm_add_epi32(abef, before.0);
            cdgh = _mm_add_epi32(cdgh, before.1);
        }
        let [a, b, e, f] = lanes(abef);
        let [c, d, g, h] = lanes(cdgh);
        *state = [a, b, c, d, e, f, g, h];
    }

    fn load(bytes: &[u8; 16]) -> __m128i {
        // SAFETY: these are 16 bytes, and any place in memory will do for them.
        unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) }
    }

    /// The highest one first.
    #[target_feature(enable = "sse4.1")]
    fn lanes(of: __m128i) -> [u32; 4] {
        [
            _mm_extract_epi32(of, 3),
            _mm_extract_epi32(of, 2),
            _mm_extract_epi32(of, 1),
            _mm_extract_epi32(of, 0),
        ]
        .map(i32::cast_unsigned)
    }
}

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().take(16).enumerate() {
        let base = i * 4;
        *slot = u32::from_be_bytes([
            block[base],
            block[base + 1],
            block[base + 2],
            block[base + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_of_the_processor_give_the_same_as_plain_code() {
        let bytes: Vec<u8> = (0..64 * 20u32).map(|i| (i * i / 7 + i) as u8).collect();
        for blocks in 0..=20 {
            let [mut quick, mut plain] = [INITIAL_STATE; 2];
            compress(&mut quick, &bytes[..blocks * 64]);
            compress_plainly(&mut plain, &bytes[..blocks * 64]);
            assert_eq!(quick, plain, "{blocks} blocks");
        }
    }

    #[test]
    fn it_does_not_matter_in_which_pieces_bytes_come() {
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 31) as u8).collect();
        for size in [1, 7, 63, 64, 65, 129, 1000] {
            let mut hasher = Sha256Hasher::new();
            bytes.chunks(size).for_each(|piece| hasher.update(piece));
            assert_eq!(hasher.finalize(), sha256(&bytes), "pieces of {size}");
        }
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// `cargo test --release -p foundation sha256 -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn how_quick_it_is() {
        let bytes = vec![7; 256 << 20];
        type Way = fn(&mut [u32; 8], &[u8]);
        for (name, way) in [("plain", compress_plainly as Way), ("best", compress)] {
            let begin = std::time::Instant::now();
            let mut state = INITIAL_STATE;
            way(&mut state, &bytes);
            let rate = bytes.len() as f64 / 1e9 / begin.elapsed().as_secs_f64();
            println!("{name}: {rate:.2} GB/s, {state:x?}");
        }
    }
}
