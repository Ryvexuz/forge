//! Pure-`std` NeDO weight loading, IEEE-754 f16 decode, and SHA-256 verification.

use crate::NumericsError;

pub const NEDO_WIDTH: usize = 96;
pub const NEDO_DEPTH: usize = 1;
pub const NEDO_MATRIX_ELEMS: usize = 115_200;
pub const NEDO_VECS_ELEMS: usize = 1_568;
pub const NEDO_F16_BYTES_LEN: usize = NEDO_MATRIX_ELEMS * 2;
pub const NEDO_F32_BYTES_LEN: usize = NEDO_MATRIX_ELEMS * 4;
pub const NEDO_VECS_BYTES_LEN: usize = NEDO_VECS_ELEMS * 4;

pub const EMBEDDED_F16_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_f16.bin");
pub const EMBEDDED_F32_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_f32.bin");
pub const EMBEDDED_VECS_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_vecs.bin");

pub const SHA256_2026_12_05_F16: &str =
    "04219c0ea4559d1c098a0237053e4678325a8afb328c463952fb0e13d49d5503";
pub const SHA256_2026_12_05_F32: &str =
    "23462c774866ccaff66584130f6e306aecc15d9bf6435c5c58730c0de48cd0ac";
pub const SHA256_2026_12_05_VECS: &str =
    "12fb41c172a0276d26bb028f14740e85f958229b64928d7c224cbac590ced458";

// Matrix element offsets inside `matrices` (115,200 elements).
pub(crate) const OFF_W1: usize = 0; // [9 -> 96] padded [16, 96]
pub(crate) const OFF_W2: usize = 1_536; // [96, 96]
pub(crate) const OFF_WP: usize = 10_752; // [96, 96]
pub(crate) const OFF_W3: usize = 19_968; // [96, 384]
pub(crate) const OFF_W4: usize = 56_832; // [384, 96]
pub(crate) const OFF_WD1: usize = 93_696; // [96, 96]
pub(crate) const OFF_WD2: usize = 102_912; // [96, 3] padded [96, 16]
pub(crate) const OFF_WS1: usize = 104_448; // [96, 96]
pub(crate) const OFF_WS2: usize = 113_664; // [96, 3] padded [96, 16]

// Vector element offsets inside `vecs` (1,568 f32 elements).
pub(crate) const OFF_B1: usize = 0;
pub(crate) const OFF_B2: usize = 96;
pub(crate) const OFF_N1_G: usize = 192;
pub(crate) const OFF_N1_B: usize = 288;
pub(crate) const OFF_BP: usize = 384;
pub(crate) const OFF_N2_G: usize = 480;
pub(crate) const OFF_N2_B: usize = 576;
pub(crate) const OFF_B3: usize = 672;
pub(crate) const OFF_B4: usize = 1_056;
pub(crate) const OFF_OUT_G: usize = 1_152;
pub(crate) const OFF_OUT_B: usize = 1_248;
pub(crate) const OFF_BD1: usize = 1_344;
pub(crate) const OFF_BD2: usize = 1_440;
pub(crate) const OFF_BS1: usize = 1_456;
pub(crate) const OFF_BS2: usize = 1_552;

/// Expected SHA-256 hex digests for NeDO weight blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NedoChecksums<'a> {
    pub f16_sha256: Option<&'a str>,
    pub f32_sha256: Option<&'a str>,
    pub vecs_sha256: &'a str,
}

impl<'a> NedoChecksums<'a> {
    pub const fn embedded_2026_12_05() -> Self {
        Self {
            f16_sha256: Some(SHA256_2026_12_05_F16),
            f32_sha256: Some(SHA256_2026_12_05_F32),
            vecs_sha256: SHA256_2026_12_05_VECS,
        }
    }
}

/// Computes the FIPS 180-4 SHA-256 digest of `data` in pure `std`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Returns lowercase hexadecimal SHA-256 digest of `data`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

/// Decodes IEEE-754 binary16 (`f16`) bits into IEEE-754 binary32 (`f32`) in pure `std`.
#[inline]
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x03ff) as u32;

    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal: normalize mantissa
        let mut e = 127 - 15 + 1;
        let mut m = frac;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03ff;
        return f32::from_bits(sign | (e << 23) | (m << 13));
    }
    if exp == 0x1f {
        let f_bits = if frac == 0 {
            0x7f80_0000
        } else {
            0x7fc0_0000 | (frac << 13)
        };
        return f32::from_bits(sign | f_bits);
    }
    let f_exp = exp + (127 - 15);
    f32::from_bits(sign | (f_exp << 23) | (frac << 13))
}

/// Encodes an `f32` to IEEE-754 binary16 (`f16`) with round-to-nearest-even in pure `std`.
#[inline]
#[must_use]
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;

    if exp == 255 {
        return sign | if frac == 0 { 0x7c00 } else { 0x7e00 | ((frac >> 13) as u16).max(1) };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let mant = (frac | 0x0080_0000) >> (1 - new_exp + 13);
        return sign | (mant as u16);
    }
    let rounded = frac + 0x0000_0fff + ((frac >> 13) & 1);
    if (rounded & 0x0080_0000) != 0 {
        let e = (new_exp + 1) as u16;
        if e >= 31 {
            sign | 0x7c00
        } else {
            sign | (e << 10)
        }
    } else {
        sign | ((new_exp as u16) << 10) | ((rounded >> 13) as u16)
    }
}

/// Validated NeDO pretrained weights (`width=96, depth=1, khis=1`).
#[derive(Debug, Clone)]
pub struct NedoWeights {
    pub matrices_f32: Vec<f32>,
    pub matrices_f16_bytes: Vec<u8>,
    pub vecs_f32: Vec<f32>,
    pub f16_sha256: String,
    pub f32_sha256: String,
    pub vecs_sha256: String,
}

impl NedoWeights {
    /// Loads the embedded `2026-12-05` Apache-2.0 NeDO checkpoint without redundant runtime SHA-256 re-hashing.
    ///
    /// Compile-time-constant embedded blobs are verified against `SHA256_2026_12_05_*` in unit tests (`tests/nedo.rs`).
    /// External/disk weights loaded via [`NedoWeights::from_bytes`] continue to run full runtime SHA-256 verification.
    pub fn embedded_2026_12_05() -> Result<Self, NumericsError> {
        Self::from_bytes_inner(
            Some(EMBEDDED_F16_BYTES),
            Some(EMBEDDED_F32_BYTES),
            EMBEDDED_VECS_BYTES,
            Some(NedoChecksums::embedded_2026_12_05()),
            false,
        )
    }

    /// Loads NeDO weights from raw binary slices, validating byte sizes, finiteness, and SHA-256 digests.
    ///
    /// At least one of `f16_bytes` or `f32_bytes` must be provided; if `f32_bytes` is omitted,
    /// `matrices_f32` is decoded from `f16_bytes`, and if `f16_bytes` is omitted, `matrices_f16_bytes`
    /// is encoded from `f32_bytes`.
    pub fn from_bytes(
        f16_bytes: Option<&[u8]>,
        f32_bytes: Option<&[u8]>,
        vecs_bytes: &[u8],
        expected: Option<NedoChecksums<'_>>,
    ) -> Result<Self, NumericsError> {
        Self::from_bytes_inner(f16_bytes, f32_bytes, vecs_bytes, expected, true)
    }

    fn from_bytes_inner(
        f16_bytes: Option<&[u8]>,
        f32_bytes: Option<&[u8]>,
        vecs_bytes: &[u8],
        expected: Option<NedoChecksums<'_>>,
        verify_sha256: bool,
    ) -> Result<Self, NumericsError> {
        if vecs_bytes.len() != NEDO_VECS_BYTES_LEN {
            return Err(NumericsError::InvalidInput("invalid NeDO vecs.bin byte length"));
        }
        let vecs_sha = if verify_sha256 {
            let digest = sha256_hex(vecs_bytes);
            if let Some(exp) = expected {
                if !digest.eq_ignore_ascii_case(exp.vecs_sha256) {
                    return Err(NumericsError::InvalidInput("NeDO vecs.bin SHA-256 mismatch"));
                }
            }
            digest
        } else {
            expected
                .map(|exp| exp.vecs_sha256.to_string())
                .unwrap_or_default()
        };
        let mut vecs_f32 = Vec::with_capacity(NEDO_VECS_ELEMS);
        for c in vecs_bytes.chunks_exact(4) {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput("non-finite value in NeDO vecs.bin"));
            }
            vecs_f32.push(v);
        }

        let matrices_f16_bytes = match f16_bytes {
            Some(b) => {
                if b.len() != NEDO_F16_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f16.bin byte length"));
                }
                if verify_sha256 {
                    let digest = sha256_hex(b);
                    if let Some(exp) = expected {
                        if let Some(exp_f16) = exp.f16_sha256 {
                            if !digest.eq_ignore_ascii_case(exp_f16) {
                                return Err(NumericsError::InvalidInput("NeDO f16.bin SHA-256 mismatch"));
                            }
                        }
                    }
                }
                b.to_vec()
            }
            None => {
                let Some(f32_raw) = f32_bytes else {
                    return Err(NumericsError::InvalidInput(
                        "either f16.bin or f32.bin must be provided",
                    ));
                };
                if f32_raw.len() != NEDO_F32_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f32.bin byte length"));
                }
                let mut out = Vec::with_capacity(NEDO_F16_BYTES_LEN);
                for c in f32_raw.chunks_exact(4) {
                    let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    out.extend_from_slice(&f32_to_f16(v).to_le_bytes());
                }
                out
            }
        };

        let matrices_f32 = match f32_bytes {
            Some(b) => {
                if b.len() != NEDO_F32_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f32.bin byte length"));
                }
                if verify_sha256 {
                    let digest = sha256_hex(b);
                    if let Some(exp) = expected {
                        if let Some(exp_f32) = exp.f32_sha256 {
                            if !digest.eq_ignore_ascii_case(exp_f32) {
                                return Err(NumericsError::InvalidInput("NeDO f32.bin SHA-256 mismatch"));
                            }
                        }
                    }
                }
                let mut out = Vec::with_capacity(NEDO_MATRIX_ELEMS);
                for c in b.chunks_exact(4) {
                    let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    if !v.is_finite() {
                        return Err(NumericsError::InvalidInput("non-finite value in NeDO f32.bin"));
                    }
                    out.push(v);
                }
                out
            }
            None => {
                let mut out = Vec::with_capacity(NEDO_MATRIX_ELEMS);
                for c in matrices_f16_bytes.chunks_exact(2) {
                    let v = f16_to_f32(u16::from_le_bytes([c[0], c[1]]));
                    if !v.is_finite() {
                        return Err(NumericsError::InvalidInput("non-finite value in NeDO f16.bin"));
                    }
                    out.push(v);
                }
                out
            }
        };

        // Ensure f16 blob has no non-finite values even when f32 was also passed
        for c in matrices_f16_bytes.chunks_exact(2) {
            let v = f16_to_f32(u16::from_le_bytes([c[0], c[1]]));
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput("non-finite value in NeDO f16.bin"));
            }
        }

        let f16_sha256 = if verify_sha256 {
            sha256_hex(&matrices_f16_bytes)
        } else {
            expected
                .and_then(|exp| exp.f16_sha256)
                .unwrap_or_default()
                .to_string()
        };
        let f32_sha256 = if verify_sha256 {
            match f32_bytes {
                Some(b) => sha256_hex(b),
                None => {
                    let mut raw = Vec::with_capacity(NEDO_F32_BYTES_LEN);
                    for v in &matrices_f32 {
                        raw.extend_from_slice(&v.to_le_bytes());
                    }
                    sha256_hex(&raw)
                }
            }
        } else {
            expected
                .and_then(|exp| exp.f32_sha256)
                .unwrap_or_default()
                .to_string()
        };

        Ok(Self {
            matrices_f32,
            matrices_f16_bytes,
            vecs_f32,
            f16_sha256,
            f32_sha256,
            vecs_sha256: vecs_sha,
        })
    }
}
